//! Optional WindowServer notifications accelerate companion movement and removal.
//! Translation/ordering callbacks wake an independent server-motion worker.
//! Resize and fallback delivery use main. AppKit and manager state stay on main.
use crate::model::Frame;
use crate::native::SLSMainConnectionID;
use cocoa::foundation::{NSPoint, NSRect, NSSize};
use libc::c_void;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

type Notify = unsafe extern "C" fn(u32, *const c_void, usize, *mut c_void);
type Register = unsafe extern "C" fn(Notify, u32, *mut c_void) -> i32;
type Request = unsafe extern "C" fn(i32, *const u32, i32) -> i32;
type Bounds = unsafe extern "C" fn(i32, u32, *mut NSRect) -> i32;
type Level = unsafe extern "C" fn(i32, u32, *mut i32) -> i32;
struct API {
    register: Register,
    request: Request,
}

static API_INSTANCE: OnceLock<Option<API>> = OnceLock::new();
static WATCHED: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
static LEAVING: Mutex<Vec<u32>> = Mutex::new(Vec::new());
// A stale on-screen snapshot can include the owner throughout its genie
// animation. Share this gate with AppKit repaint and server registration.
static SUPPRESSED: LazyLock<Mutex<HashMap<u32, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static QUEUED: AtomicBool = AtomicBool::new(false);
static REORDER: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static MOVED: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) unsafe fn live_bounds(id: u32) -> Option<Frame> {
    static BOUNDS: OnceLock<Option<Bounds>> = OnceLock::new();
    let get = BOUNDS
        .get_or_init(|| {
            let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"SLSGetWindowBounds".as_ptr());
            if symbol.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, Bounds>(symbol))
            }
        })
        .as_ref()?;
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    if get(SLSMainConnectionID(), id, &mut rect) != 0 {
        return None;
    }
    let frame = Frame {
        x: rect.origin.x,
        y: rect.origin.y,
        width: rect.size.width,
        height: rect.size.height,
    };
    [frame.x, frame.y, frame.width, frame.height]
        .iter()
        .all(|v| v.is_finite())
        .then_some(frame)
        .filter(|f| f.width > 0.0 && f.height > 0.0)
}

pub(crate) unsafe fn live_level(id: u32) -> Option<i32> {
    static LEVEL: OnceLock<Option<Level>> = OnceLock::new();
    let get = LEVEL
        .get_or_init(|| {
            let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"SLSGetWindowLevel".as_ptr());
            if symbol.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, Level>(symbol))
            }
        })
        .as_ref()?;
    let mut level = 0;
    (get(SLSMainConnectionID(), id, &mut level) == 0).then_some(level)
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

unsafe fn dispatch_get_main_queue() -> *mut c_void {
    std::ptr::addr_of!(_dispatch_main_q).cast_mut()
}

unsafe fn api() -> Option<&'static API> {
    API_INSTANCE.get_or_init(|| {
        let register = libc::dlsym(libc::RTLD_DEFAULT, c"SLSRegisterNotifyProc".as_ptr());
        let request = libc::dlsym(libc::RTLD_DEFAULT, c"SLSRequestNotificationsForWindows".as_ptr());
        if register.is_null() || request.is_null() {
            eprintln!("i3osx: optional WindowServer notifications unavailable; using AX and reconciliation");
            return None;
        }
        let api = API { register: std::mem::transmute::<*mut c_void, Register>(register), request: std::mem::transmute::<*mut c_void, Request>(request) };
        // No front-change subscription: our own companion ordering can itself emit
        // those events. AX/workspace focus notifications already cover activation.
        let mut success = true;
        for event in [806,807,808,816,1204,1326] {
            success &= (api.register)(notify,event,std::ptr::null_mut()) == 0;
        }
        eprintln!("i3osx: optional WindowServer decoration subscriptions registered={success}");
        Some(api)
    }).as_ref()
}

pub(crate) unsafe fn observe_session() {
    let _ = api();
}

pub(crate) unsafe fn watch(ids: HashSet<u32>) {
    let watched = WATCHED.get_or_init(|| Mutex::new(HashSet::new()));
    let added: Vec<_> = {
        let mut current = watched.lock().unwrap();
        if *current == ids {
            return;
        }
        let added = ids.difference(&current).copied().collect();
        *current = ids;
        added
    };
    // Do not hold WATCHED across a native call that can deliver notifications.
    if let Some(api) = api() {
        if !added.is_empty() {
            let _ = (api.request)(SLSMainConnectionID(), added.as_ptr(), added.len() as i32);
        }
    }
}

pub(crate) fn is_leaving(id: u32) -> bool {
    let mut suppressed = SUPPRESSED.lock().unwrap();
    suppressed.retain(|_, until| *until > Instant::now());
    suppressed.contains_key(&id)
}

pub(crate) unsafe fn owner_leaving(id: u32) {
    SUPPRESSED
        .lock()
        .unwrap()
        .insert(id, Instant::now() + Duration::from_secs(1));
    // Commit order-out on the notification thread, before dispatching AppKit
    // destruction. Removal serializes against every server-motion write.
    crate::companion_motion::suspend(id);
    LEAVING.lock().unwrap().push(id);
    queue_delivery();
}

pub(crate) fn owner_restored(id: u32) {
    SUPPRESSED.lock().unwrap().remove(&id);
    LEAVING.lock().unwrap().retain(|owner| *owner != id);
}

unsafe fn queue_delivery() {
    if !QUEUED.swap(true, Ordering::AcqRel) {
        dispatch_async_f(dispatch_get_main_queue(), std::ptr::null_mut(), deliver);
    }
}

unsafe extern "C" fn notify(event: u32, data: *const c_void, length: usize, _: *mut c_void) {
    if event == 1204 {
        crate::mission_control::enter();
        return;
    }
    if data.is_null() || length < std::mem::size_of::<u32>() {
        return;
    }
    let id = (data as *const u32).read_unaligned();
    let relevant = WATCHED.get().is_some_and(|watched| {
        if matches!(event, 816 | 1326) {
            // Movement can retry; dropping minimize-start loses its timing.
            watched.lock().unwrap().contains(&id)
        } else {
            watched.try_lock().is_ok_and(|w| w.contains(&id))
        }
    });
    if !relevant {
        return;
    }
    if matches!(event, 806 | 807) {
        // Sample fresh server geometry inline, serialized with the fallback
        // worker so a callback cannot rewind a newer sample.
        if crate::companion_motion::notified_motion(id) {
            return;
        }
        // RetroMac also handles main-thread server events inline. Avoid adding
        // another run-loop turn of visible lag, but never re-enter an active
        // manager operation or touch AppKit from a WindowServer worker thread.
        if libc::pthread_main_np() != 0
            && crate::events::try_with_manager(|manager| {
                manager.track_decoration_owner(id);
            })
        {
            return;
        }
        MOVED.lock().unwrap().insert(id);
    }
    if matches!(event, 816 | 1326) {
        owner_leaving(id);
        return;
    }
    if event == 808 {
        if crate::companion_motion::reorder(id) {
            return;
        }
        REORDER.lock().unwrap().insert(id);
    }
    queue_delivery();
}

extern "C" fn deliver(_: *mut c_void) {
    QUEUED.store(false, Ordering::Release);
    let ids = std::mem::take(&mut *LEAVING.lock().unwrap());
    let reorder: Vec<_> = REORDER.lock().unwrap().drain().collect();
    let moved: Vec<_> = MOVED.lock().unwrap().drain().collect();
    crate::events::with_manager(|manager| unsafe {
        manager.window_server_decorations_changed(&ids, &reorder, &moved);
    });
}

/// Inject the production callback only for a panel owned by the smoke process.
/// The caller never minimizes a real application or runs a Dock animation.
pub(crate) unsafe fn smoke_minimize_start(owner: u32) {
    watch(HashSet::from([owner]));
    notify(
        816,
        std::ptr::from_ref(&owner).cast(),
        4,
        std::ptr::null_mut(),
    );
    watch(HashSet::new());
}
