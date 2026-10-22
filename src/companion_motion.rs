//! Translation-only WindowServer path. No AppKit objects or foreign writes here.
//! The registry lock serializes moves against removal before a panel is destroyed.
use crate::model::Frame;
use crate::native::{SLSMainConnectionID, SLSOrderWindow};
use cocoa::foundation::NSPoint;
use core_foundation::base::{CFRelease, CFTypeRef};
use libc::c_void;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, OnceLock};
use std::time::Duration;

type Create = unsafe extern "C" fn(i32) -> CFTypeRef;
type Move = unsafe extern "C" fn(CFTypeRef, u32, NSPoint);
type Commit = unsafe extern "C" fn(CFTypeRef, i32);
type Order = unsafe extern "C" fn(CFTypeRef, u32, i32, u32);

struct Api {
    create: Create,
    move_window: Move,
    commit: Commit,
    order: Order,
}

#[derive(Clone, Copy)]
pub(crate) struct Surface {
    pub(crate) id: u32,
    pub(crate) dx: f64,
    pub(crate) dy: f64,
}

struct Motion {
    frame: Frame,
    observed: Frame,
    ring: Surface,
    title: Option<Surface>,
    moved: bool,
    border_visible: bool,
    order_dirty: bool,
    revision: u64,
}

static WINDOWS: LazyLock<Mutex<HashMap<u32, Motion>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static REVISION: AtomicU64 = AtomicU64::new(1);
static WAKE: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
static PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
}

fn wake() {
    let mut generation = WAKE.0.lock().unwrap();
    *generation = generation.wrapping_add(1);
    WAKE.1.notify_one();
}

fn start_worker() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("i3osx-companion-motion".into())
            .spawn(|| unsafe {
                let result = libc::pthread_set_qos_class_self_np(
                    libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                    0,
                );
                if result != 0 {
                    eprintln!("i3osx: could not set companion motion QoS ({result})");
                }
                let mut last_generation = 0;
                let mut was_active = false;
                loop {
                    let generation = *WAKE.0.lock().unwrap();
                    let entries: Vec<_> = WINDOWS
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(&id, m)| (id, m.revision))
                        .collect();
                    let active = !entries.is_empty()
                        && (PROBE_ACTIVE.load(Ordering::Relaxed)
                            || CGEventSourceButtonState(0, 0)
                            || CGEventSourceButtonState(0, 1));
                    if active || was_active || generation != last_generation {
                        let _pool = crate::native::AutoreleasePoolGuard::new();
                        for (owner, revision) in &entries {
                            // Native dragging can raise the owner after its move
                            // notification. Reassert relative order throughout
                            // the gesture, including samples without movement.
                            sample_owner(*owner, *revision, active);
                        }
                    }
                    last_generation = generation;
                    was_active = active;
                    let guard = WAKE.0.lock().unwrap();
                    if *guard == generation {
                        if entries.is_empty() {
                            drop(WAKE.1.wait(guard).unwrap());
                        } else {
                            drop(
                                WAKE.1
                                    .wait_timeout(
                                        guard,
                                        Duration::from_secs_f64(if active {
                                            1.0 / 120.0
                                        } else {
                                            1.0 / 60.0
                                        }),
                                    )
                                    .unwrap(),
                            );
                        }
                    }
                }
            })
            .expect("companion motion worker");
    });
}

unsafe fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let create = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionCreate".as_ptr());
        let move_window = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"SLSTransactionMoveWindowWithGroup".as_ptr(),
        );
        let commit = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionCommit".as_ptr());
        let order = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionOrderWindow".as_ptr());
        if create.is_null() || move_window.is_null() || commit.is_null() || order.is_null() {
            eprintln!("i3osx: direct companion transactions unavailable; using AppKit tracking");
            return None;
        }
        Some(Api {
            create: std::mem::transmute::<*mut c_void, Create>(create),
            move_window: std::mem::transmute::<*mut c_void, Move>(move_window),
            commit: std::mem::transmute::<*mut c_void, Commit>(commit),
            order: std::mem::transmute::<*mut c_void, Order>(order),
        })
    })
    .as_ref()
}

/// Only IDs obtained from our own NSPanel.windowNumber are registered as surfaces.
pub(crate) unsafe fn register(
    owner: u32,
    frame: Frame,
    ring: Surface,
    title: Option<Surface>,
    border_visible: bool,
) {
    if owner == 0
        || ring.id == 0
        || owner == ring.id
        || title.is_some_and(|s| s.id == owner || s.id == 0)
        || api().is_none()
    {
        return;
    }
    WINDOWS.lock().unwrap().insert(
        owner,
        Motion {
            frame,
            observed: frame,
            ring,
            title,
            moved: false,
            border_visible,
            order_dirty: true,
            revision: REVISION.fetch_add(1, Ordering::Relaxed),
        },
    );
    start_worker();
    wake();
}

pub(crate) fn remove(owner: u32, ring: u32) -> Option<Frame> {
    let mut windows = WINDOWS.lock().unwrap();
    if windows.get(&owner).is_some_and(|m| m.ring.id == ring) {
        let motion = windows.remove(&owner).unwrap();
        return motion.moved.then_some(motion.frame);
    }
    None
}

pub(crate) fn suspend(owner: u32) {
    if let Ok(mut windows) = WINDOWS.try_lock() {
        windows.remove(&owner);
    }
}

/// Notifications wake the single writer; their cached geometry cannot rewind a
/// newer independent sample. Resizes still fall back to main/AppKit.
pub(crate) unsafe fn follow(owner: u32) -> bool {
    let handled = match WINDOWS.try_lock() {
        Ok(windows) => windows
            .get(&owner)
            .map(|m| translation_only(m.frame, m.observed)),
        // Do not let a transient registry contention send stale callback
        // geometry through AppKit while the single writer is committing.
        // The independent sampler and main tracking timer will retry resizes.
        Err(_) => return true,
    };
    if handled.is_some() {
        wake();
    }
    handled.unwrap_or(false)
}

pub(crate) fn sampled_frame(owner: u32) -> Option<Frame> {
    WINDOWS.try_lock().ok()?.get(&owner).map(|m| m.observed)
}

pub(crate) fn reorder(owner: u32) -> bool {
    let found = if let Ok(mut windows) = WINDOWS.try_lock() {
        if let Some(motion) = windows.get_mut(&owner) {
            motion.order_dirty = true;
            true
        } else {
            false
        }
    } else {
        false
    };
    if found {
        wake();
    }
    found
}

unsafe fn sample_owner(owner: u32, revision: u64, force_order: bool) {
    // One-window metadata comes directly from the server even when the main loop
    // or its notification cache is behind a foreign app's native drag.
    let Some(frame) = server_bounds(owner) else {
        return;
    };
    let Ok(mut windows) = WINDOWS.try_lock() else {
        return;
    };
    let Some(motion) = windows.get_mut(&owner).filter(|m| m.revision == revision) else {
        return;
    };
    motion.observed = frame;
    let moved = (motion.frame.x - frame.x).abs() > 0.01 || (motion.frame.y - frame.y).abs() > 0.01;
    let translate = translation_only(motion.frame, frame) && moved;
    let order = force_order || moved || motion.order_dirty;
    if translate || order {
        // Position and stacking land together, without a second commit exposing
        // an intermediate frame where the native owner covers its companions.
        let applied = transact(
            translate.then_some(frame),
            order.then_some((owner, motion.border_visible)),
            motion.ring,
            motion.title,
            false,
        );
        if translate && applied {
            motion.frame = frame;
            motion.moved = true;
        }
        motion.order_dirty = !applied;
    }
}

unsafe fn move_surfaces(
    frame: Frame,
    ring: Surface,
    title: Option<Surface>,
    synchronous: bool,
) -> bool {
    transact(Some(frame), None, ring, title, synchronous)
}

unsafe fn transact(
    frame: Option<Frame>,
    order: Option<(u32, bool)>,
    ring: Surface,
    title: Option<Surface>,
    synchronous: bool,
) -> bool {
    let Some(api) = api() else {
        return false;
    };
    let transaction = (api.create)(SLSMainConnectionID());
    if transaction.is_null() {
        return false;
    }
    if let Some(frame) = frame {
        for surface in Some(ring).into_iter().chain(title) {
            (api.move_window)(
                transaction,
                surface.id,
                NSPoint::new(frame.x + surface.dx, frame.y + surface.dy),
            );
        }
    }
    if let Some((owner, border_visible)) = order {
        let mut above = owner;
        if let Some(title) = title {
            (api.order)(transaction, title.id, 1, above);
            above = title.id;
        }
        if border_visible {
            (api.order)(transaction, ring.id, 1, above);
        }
    }
    (api.commit)(transaction, i32::from(synchronous));
    CFRelease(transaction);
    true
}

fn translation_only(old: Frame, new: Frame) -> bool {
    (old.width - new.width).abs() <= 0.01 && (old.height - new.height).abs() <= 0.01
}

/// Exercise the production transaction path off main, using only clear panels
/// created by the smoke process. Public server snapshots check both surface IDs.
pub(crate) unsafe fn smoke_pair(
    base: Frame,
    ring: Surface,
    title: Surface,
) -> Result<Frame, String> {
    let worker = std::thread::spawn(move || unsafe {
        let _pool = crate::native::AutoreleasePoolGuard::new();
        let mut last = base;
        for step in 0..64 {
            let frame = Frame {
                x: base.x + if step % 2 == 0 { 120.0 } else { -40.0 },
                y: base.y + (step % 5) as f64 * 50.0,
                ..base
            };
            if !move_surfaces(frame, ring, Some(title), false) {
                return Err("direct companion transaction unavailable".into());
            }
            // Server metadata can lag transaction submission under load. Check
            // eventual geometry with a bounded deadline, not CPU scheduling.
            let deadline = std::time::Instant::now() + Duration::from_millis(250);
            while smoke_position(frame, ring, title).is_err() {
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "direct companion position diverged at step {step}: ring={:?} title={:?} expected={frame:?}",
                        server_bounds(ring.id),
                        server_bounds(title.id)
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            last = frame;
        }
        Ok(last)
    });
    // AppKit-created layer-backed panels still need their initial asynchronous
    // presentation work serviced. This test checks the transaction/handoff;
    // the separate empty-panel probe deliberately blocks main throughout.
    use cocoa::base::id;
    use objc::{class, msg_send, sel, sel_impl};
    let run_loop: id = msg_send![class!(NSRunLoop), currentRunLoop];
    while !worker.is_finished() {
        let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.005_f64];
        let _: () = msg_send![run_loop, runUntilDate: until];
    }
    worker
        .join()
        .map_err(|_| "motion worker panicked".to_string())?
}

pub(crate) unsafe fn smoke_position(
    frame: Frame,
    ring: Surface,
    title: Surface,
) -> Result<(), String> {
    for surface in [ring, title] {
        let actual = own_server_origin(surface.id).ok_or("offscreen server panel missing")?;
        if (actual.0 - frame.x - surface.dx).abs() > 0.51
            || (actual.1 - frame.y - surface.dy).abs() > 0.51
        {
            return Err("AppKit did not reconcile the last direct server position".into());
        }
    }
    Ok(())
}

/// The caller's main loop deliberately stays blocked. Only the independent
/// tracker may follow these 16 moves/raises of an empty transparent probe window.
pub(crate) unsafe fn smoke_independent_tracking(
    base: Frame,
    owner: u32,
    ring: Surface,
    title: Surface,
) -> Result<Frame, String> {
    struct Cleanup {
        owner: u32,
        ring: u32,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            PROBE_ACTIVE.store(false, Ordering::Relaxed);
            remove(self.owner, self.ring);
            wake();
        }
    }
    let _cleanup = Cleanup {
        owner,
        ring: ring.id,
    };
    register(owner, base, ring, Some(title), true);
    PROBE_ACTIVE.store(true, Ordering::Relaxed);
    wake();
    let mut last = base;
    for step in 0..16 {
        let frame = Frame {
            x: base.x + if step % 2 == 0 { 2.0 } else { 4.0 },
            y: base.y + (step % 4) as f64 * 2.0,
            ..base
        };
        // This ID is created exclusively by the smoke process, never a user app.
        if !move_surfaces(
            frame,
            Surface {
                id: owner,
                dx: 0.0,
                dy: 0.0,
            },
            None,
            true,
        ) || SLSOrderWindow(SLSMainConnectionID(), owner, 1, 0) != 0
        {
            return Err("transparent probe owner move/raise failed".into());
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        loop {
            if smoke_position(frame, ring, title).is_ok() && smoke_order(owner, ring.id, title.id) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "independent tracking/order did not settle at step {step}: position={:?} observed={:?} owner={:?} ranks={:?}",
                    smoke_position(frame, ring, title),
                    sampled_frame(owner),
                    server_bounds(owner),
                    smoke_ranks(owner, ring.id, title.id)
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        last = frame;
    }
    Ok(last)
}

unsafe fn smoke_order(owner: u32, ring: u32, title: u32) -> bool {
    matches!(smoke_ranks(owner, ring, title), [Some(r),Some(t),Some(o)] if r<o && t<o)
}

unsafe fn smoke_ranks(owner: u32, ring: u32, title: u32) -> [Option<isize>; 3] {
    // Only the on-screen list guarantees front-to-back ordering. These are
    // transparent, empty probe panels, with no pixels or user interaction.
    let list = crate::native::CGWindowListCopyWindowInfo(1, 0);
    if list.is_null() {
        return [None; 3];
    }
    let mut ranks = [None; 3];
    for index in 0..crate::native::CFArrayGetCount(list) {
        let info = crate::native::CFArrayGetValueAtIndex(list, index) as cocoa::base::id;
        if let Some(id) = crate::native::nsdict_i64(info, "kCGWindowNumber") {
            for (slot, target) in [ring, title, owner].iter().enumerate() {
                if id == *target as i64 {
                    ranks[slot] = Some(index);
                }
            }
        }
    }
    CFRelease(list as CFTypeRef);
    ranks
}

unsafe fn own_server_origin(window: u32) -> Option<(f64, f64)> {
    server_bounds(window).map(|f| (f.x, f.y))
}

unsafe fn server_bounds(window: u32) -> Option<Frame> {
    use cocoa::base::id;
    let list = crate::native::CGWindowListCopyWindowInfo(1 << 3, window);
    if list.is_null() {
        return None;
    }
    let result = if crate::native::CFArrayGetCount(list) > 0 {
        let info = crate::native::CFArrayGetValueAtIndex(list, 0) as id;
        crate::native::nsdict_bounds(info, "kCGWindowBounds")
    } else {
        None
    };
    CFRelease(list as CFTypeRef);
    result.filter(|f| {
        [f.x, f.y, f.width, f.height].iter().all(|v| v.is_finite())
            && f.width > 0.0
            && f.height > 0.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_panel_removal_preserves_its_replacement_and_last_server_frame() {
        let owner = u32::MAX - 10;
        let frame = Frame {
            x: 2000.0,
            y: -500.0,
            width: 700.0,
            height: 400.0,
        };
        WINDOWS.lock().unwrap().insert(
            owner,
            Motion {
                frame,
                ring: Surface {
                    id: 42,
                    dx: -2.0,
                    dy: -24.0,
                },
                title: None,
                moved: true,
                observed: frame,
                border_visible: true,
                order_dirty: false,
                revision: 0,
            },
        );
        assert!(remove(owner, 41).is_none());
        assert!(WINDOWS.lock().unwrap().contains_key(&owner));
        let last = remove(owner, 42).unwrap();
        assert_eq!((last.x, last.y), (frame.x, frame.y));
        assert!(!WINDOWS.lock().unwrap().contains_key(&owner));
    }
    #[test]
    fn translations_allow_large_reversals_but_resizes_require_appkit() {
        let old = Frame {
            x: -1000.0,
            y: 200.0,
            width: 700.0,
            height: 400.0,
        };
        assert!(translation_only(
            old,
            Frame {
                x: 2500.0,
                y: -500.0,
                ..old
            }
        ));
        assert!(!translation_only(
            old,
            Frame {
                width: 701.0,
                ..old
            }
        ));
        assert!(!translation_only(
            old,
            Frame {
                height: 400.5,
                ..old
            }
        ));
    }
}
