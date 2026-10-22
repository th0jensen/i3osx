//! Translation-only WindowServer path. No foreign writes. Infrequent resting
//! transitions reconcile AppKit levels on main; translation never uses AppKit.
//! The registry lock serializes moves against removal before a panel is destroyed.
use crate::model::Frame;
use crate::native::SLSMainConnectionID;
use cocoa::foundation::NSPoint;
use core_foundation::base::{CFRelease, CFTypeRef};
use libc::c_void;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

type Create = unsafe extern "C" fn(i32) -> CFTypeRef;
type Move = unsafe extern "C" fn(CFTypeRef, u32, NSPoint);
type Commit = unsafe extern "C" fn(CFTypeRef, i32);
type Order = unsafe extern "C" fn(CFTypeRef, u32, i32, u32);
type SetLevel = unsafe extern "C" fn(CFTypeRef, u32, i32);
type GetSublevel = unsafe extern "C" fn(i32, u32) -> i32;

struct Api {
    create: Create,
    move_window: Move,
    commit: Commit,
    order: Order,
    set_level: SetLevel,
    set_sublevel: SetLevel,
    get_sublevel: GetSublevel,
}

#[derive(Clone, Copy)]
pub(crate) struct Surface {
    pub(crate) id: u32,
    pub(crate) dx: f64,
    pub(crate) dy: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stack {
    level: i32,
    sublevel: i32,
}

unsafe fn owner_stack(owner: u32, level: i32) -> Option<Stack> {
    Some(Stack {
        level,
        // Native drags can repeatedly raise the owner within its level. Give
        // active chrome one sublevel of priority, never a higher window level.
        sublevel: (api()?.get_sublevel)(SLSMainConnectionID(), owner)
            .saturating_add(i32::from(is_active(owner))),
    })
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
    stack: Option<Stack>,
    ordered_at: Option<Instant>,
}

static WINDOWS: LazyLock<Mutex<HashMap<u32, Motion>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static REVISION: AtomicU64 = AtomicU64::new(1);
static WAKE: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
// 0: real input; 1: probe gesture; 2: probe idle (ignore real user input).
static PROBE_MODE: AtomicU8 = AtomicU8::new(0);
static ACTIVE_OWNER: AtomicU32 = AtomicU32::new(0);
static INTERACTION_OWNER: AtomicU32 = AtomicU32::new(u32::MAX);
static AWAITING_NATIVE_FOCUS: AtomicBool = AtomicBool::new(false);
static PROBE_SAMPLES: AtomicU64 = AtomicU64::new(0);
static SAMPLE_WRITER: Mutex<()> = Mutex::new(());
static OVERVIEW_FADE: Mutex<Option<Instant>> = Mutex::new(None);
static OVERVIEW_SAMPLES: AtomicU64 = AtomicU64::new(0);
static OVERVIEW_TRANSFORMED: AtomicU64 = AtomicU64::new(0);
// AX writes are independently capped. The server-only follower uses a shorter
// interval during input to reduce the phase gap after native server-side moves.
pub(crate) const ACTIVE_SAMPLE_PERIOD: Duration = Duration::from_nanos(4_166_667);
const ACTIVE_FOLLOW_PERIOD: Duration = Duration::from_millis(1);
// Retained across AppKit registration handoffs, so inactive title redraws do
// not repeatedly query the foreign owner. Invalidated when hidden/destroyed.
static RESTING_STACKS: LazyLock<Mutex<HashMap<u32, Stack>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn focus(owner: Option<u32>) {
    if INTERACTION_OWNER.load(Ordering::Acquire) == u32::MAX
        && !AWAITING_NATIVE_FOCUS.load(Ordering::Acquire)
    {
        activate(owner);
    }
}

/// A fresh native focus read may finish the mouse-up handoff. Cached decoration
/// specs and delayed background-app notifications must not revive old focus.
pub(crate) fn confirm_native_focus(owner: Option<u32>) {
    AWAITING_NATIVE_FOCUS.store(false, Ordering::Release);
    if INTERACTION_OWNER.load(Ordering::Acquire) == u32::MAX {
        activate(owner);
    }
}

pub(crate) fn interact(owner: Option<u32>) {
    AWAITING_NATIVE_FOCUS.store(false, Ordering::Release);
    INTERACTION_OWNER.store(owner.unwrap_or(0), Ordering::Release);
    activate(owner);
}

pub(crate) fn release_interaction() {
    if INTERACTION_OWNER.swap(u32::MAX, Ordering::AcqRel) != u32::MAX {
        // Keep the interacted owner's style and tracking until a new native
        // read confirms the post-gesture focus. Never replay pre-drag focus.
        AWAITING_NATIVE_FOCUS.store(true, Ordering::Release);
    }
}

/// Application deactivation is authoritative even if a mouse-up/native-focus
/// handoff is pending. Do not let cached paint specs re-activate that owner.
pub(crate) fn invalidate_focus() {
    INTERACTION_OWNER.store(u32::MAX, Ordering::Release);
    AWAITING_NATIVE_FOCUS.store(true, Ordering::Release);
    activate(None);
}

pub(crate) fn activate(owner: Option<u32>) {
    let owner = owner.unwrap_or(0);
    let previous = ACTIVE_OWNER.swap(owner, Ordering::AcqRel);
    if previous != owner {
        let mut windows = WINDOWS.lock().unwrap();
        if let Some(motion) = windows.get_mut(&previous) {
            unsafe {
                let _pool = crate::native::AutoreleasePoolGuard::new();
                rest_owner(previous, motion, true);
            }
        }
        if let Some(motion) = windows.get_mut(&owner) {
            motion.order_dirty = true;
        }
        drop(windows);
        wake();
    }
}

pub(crate) fn forget_resting_stack(ring: u32) {
    RESTING_STACKS.lock().unwrap().remove(&ring);
}

unsafe fn rest_owner(owner: u32, motion: &mut Motion, refresh: bool) {
    if crate::mission_control::active() {
        return;
    }
    let mut cached = RESTING_STACKS.lock().unwrap();
    if !refresh && cached.contains_key(&motion.ring.id) {
        return;
    }
    let Some((_, level)) = server_state(owner) else {
        return;
    };
    let Some(api) = api() else { return };
    let stack = Stack {
        level,
        sublevel: (api.get_sublevel)(SLSMainConnectionID(), owner),
    };
    if !crate::decoration::set_resting_levels(
        motion.ring.id,
        motion.title.map(|s| s.id),
        level as i64,
    ) {
        return;
    }
    if transact(
        None,
        Some((owner, motion.border_visible, stack)),
        motion.ring,
        motion.title,
        true,
    ) {
        // A level demotion and relative order in one transaction can settle
        // at the front of the new band on this host. Once demotion commits,
        // explicitly insert our surfaces directly above the resting owner.
        crate::decoration::order_resting_panels(
            owner,
            motion.border_visible.then_some(motion.ring.id),
            motion.title.map(|s| s.id),
        );
        cached.insert(motion.ring.id, stack);
        motion.stack = Some(stack);
        motion.order_dirty = false;
        motion.ordered_at = Some(Instant::now());
    }
}

pub(crate) fn is_active(owner: u32) -> bool {
    owner != 0 && ACTIVE_OWNER.load(Ordering::Acquire) == owner
}

pub(crate) fn presentation_owner(native_owner: Option<u32>) -> Option<u32> {
    if INTERACTION_OWNER.load(Ordering::Acquire) != u32::MAX
        || AWAITING_NATIVE_FOCUS.load(Ordering::Acquire)
    {
        Some(ACTIVE_OWNER.load(Ordering::Acquire)).filter(|owner| *owner != 0)
    } else {
        native_owner
    }
}

pub(crate) unsafe fn mission_control_changed(hidden: bool) {
    let mut windows = WINDOWS.lock().unwrap();
    if hidden {
        OVERVIEW_SAMPLES.store(0, Ordering::Relaxed);
        OVERVIEW_TRANSFORMED.store(0, Ordering::Relaxed);
    }
    *OVERVIEW_FADE.lock().unwrap() =
        if hidden && !windows.is_empty() && crate::companion_presentation::available() {
            Some(Instant::now())
        } else {
            None
        };
    if hidden {
        if OVERVIEW_FADE.lock().unwrap().is_none()
            && let Some(api) = api()
        {
            let tx = (api.create)(SLSMainConnectionID());
            if !tx.is_null() {
                for motion in windows.values() {
                    for s in Some(motion.ring).into_iter().chain(motion.title) {
                        (api.order)(tx, s.id, 0, 0);
                    }
                }
                (api.commit)(tx, 0);
                CFRelease(tx);
            }
        }
    } else {
        if let Some(api) = api() {
            let tx = (api.create)(SLSMainConnectionID());
            if !tx.is_null() {
                for motion in windows.values() {
                    for s in Some(motion.ring).into_iter().chain(motion.title) {
                        crate::companion_presentation::apply(
                            tx,
                            s,
                            crate::companion_presentation::Transform::normal(motion.frame),
                            1.0,
                        );
                    }
                }
                (api.commit)(tx, 0);
                CFRelease(tx);
            }
        }
        for motion in windows.values_mut() {
            motion.order_dirty = true;
        }
    }
    drop(windows);
    wake();
}

/// Main/AppKit hide requests during overview must not tear down the bounded
/// server fade or its retained suppressed registry. Destruction still removes it.
pub(crate) fn retained_for_overview(owner: u32, ring: u32) -> bool {
    WINDOWS
        .lock()
        .unwrap()
        .get(&owner)
        .is_some_and(|m| m.ring.id == ring)
}

pub(crate) fn overview_fading() -> bool {
    OVERVIEW_FADE.lock().unwrap().is_some()
}

unsafe fn overview_tick() -> bool {
    let Some(start) = *OVERVIEW_FADE.lock().unwrap() else {
        return false;
    };
    let mut windows = WINDOWS.lock().unwrap();
    if !crate::mission_control::active() || *OVERVIEW_FADE.lock().unwrap() != Some(start) {
        return false;
    }
    let Some(api) = api() else {
        *OVERVIEW_FADE.lock().unwrap() = None;
        return false;
    };
    let tx = (api.create)(SLSMainConnectionID());
    if tx.is_null() {
        if start.elapsed() >= crate::companion_presentation::FADE_DURATION {
            for motion in windows.values() {
                for s in Some(motion.ring).into_iter().chain(motion.title) {
                    crate::native::SLSOrderWindow(SLSMainConnectionID(), s.id, 0, 0);
                }
            }
            *OVERVIEW_FADE.lock().unwrap() = None;
            crate::mission_control::fade_finished();
            return false;
        }
        return true;
    }
    let elapsed = start.elapsed();
    let finished = elapsed >= crate::companion_presentation::FADE_DURATION || windows.is_empty();
    let alpha = crate::companion_presentation::fade_alpha(elapsed);
    for (&owner, motion) in windows.iter_mut() {
        let pose = if !finished {
            crate::window_events::live_bounds(owner)
                .zip(crate::companion_presentation::owner_transform(owner))
                .filter(|(frame, _)| translation_only(motion.frame, *frame))
        } else {
            None
        };
        if let Some((frame, transform)) = pose {
            OVERVIEW_SAMPLES.fetch_add(1, Ordering::Relaxed);
            if transform != crate::companion_presentation::Transform::normal(frame) {
                OVERVIEW_TRANSFORMED.fetch_add(1, Ordering::Relaxed);
            }
            if PROBE_MODE.load(Ordering::Relaxed) != 0 {
                PROBE_SAMPLES.fetch_add(1, Ordering::Relaxed);
            }
            for s in Some(motion.ring).into_iter().chain(motion.title) {
                (api.move_window)(tx, s.id, NSPoint::new(frame.x + s.dx, frame.y + s.dy));
                crate::companion_presentation::apply(tx, s, transform, alpha);
            }
            if (motion.frame.x - frame.x).abs() > 0.01 || (motion.frame.y - frame.y).abs() > 0.01 {
                motion.frame = frame;
                motion.moved = true;
            }
            motion.observed = frame;
        } else {
            for s in Some(motion.ring).into_iter().chain(motion.title) {
                (api.order)(tx, s.id, 0, 0);
                crate::companion_presentation::apply(
                    tx,
                    s,
                    crate::companion_presentation::Transform::normal(motion.frame),
                    0.0,
                );
            }
        }
    }
    (api.commit)(tx, 0);
    CFRelease(tx);
    if finished {
        *OVERVIEW_FADE.lock().unwrap() = None;
        crate::mission_control::fade_finished();
        eprintln!(
            "i3osx: overview entry fade complete; samples={} transformed-samples={}; tracking paused",
            OVERVIEW_SAMPLES.load(Ordering::Relaxed),
            OVERVIEW_TRANSFORMED.load(Ordering::Relaxed)
        );
    }
    !finished
}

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
                let mut last_idle_check = Instant::now();
                let mut last_order_repair = Instant::now();
                loop {
                    let started = Instant::now();
                    let generation = *WAKE.0.lock().unwrap();
                    if crate::mission_control::active() {
                        let fading = overview_tick();
                        let guard = WAKE.0.lock().unwrap();
                        if *guard == generation {
                            if fading {
                                drop(
                                    WAKE.1
                                        .wait_timeout(
                                            guard,
                                            crate::companion_presentation::FADE_INTERVAL
                                                .saturating_sub(started.elapsed()),
                                        )
                                        .unwrap(),
                                );
                            } else {
                                drop(WAKE.1.wait(guard).unwrap());
                            }
                        }
                        continue;
                    }
                    let owner = ACTIVE_OWNER.load(Ordering::Acquire);
                    let entry = WINDOWS
                        .lock()
                        .unwrap()
                        .get(&owner)
                        .map(|m| (owner, m.revision));
                    let probe_mode = PROBE_MODE.load(Ordering::Relaxed);
                    let active = entry.is_some()
                        && (probe_mode == 1
                            || (probe_mode == 0
                                && (CGEventSourceButtonState(0, 0)
                                    || CGEventSourceButtonState(0, 1))));
                    // Focus can raise an owner without moving it or reliably
                    // delivering a move/order callback. Repair idle order too.
                    let idle_check = last_idle_check.elapsed() >= Duration::from_millis(100);
                    if active || was_active || idle_check || generation != last_generation {
                        let _pool = crate::native::AutoreleasePoolGuard::new();
                        let repair_order = idle_check
                            || (active && last_order_repair.elapsed() >= Duration::from_millis(8));
                        if let Some((owner, revision)) = entry {
                            // Read at the motion cadence, but do not issue a
                            // thousand stationary stacking transactions/second.
                            // Movement, strata changes and order notifications
                            // still repair stacking in the same transaction.
                            sample_owner(owner, revision, repair_order);
                        }
                        if repair_order {
                            last_order_repair = Instant::now();
                        }
                        if idle_check {
                            last_idle_check = Instant::now();
                        }
                    }
                    last_generation = generation;
                    was_active = active;
                    let guard = WAKE.0.lock().unwrap();
                    if *guard == generation {
                        if entry.is_none() {
                            drop(WAKE.1.wait(guard).unwrap());
                        } else {
                            drop(
                                WAKE.1
                                    .wait_timeout(
                                        guard,
                                        if active {
                                            ACTIVE_FOLLOW_PERIOD.saturating_sub(started.elapsed())
                                        } else {
                                            Duration::from_secs_f64(1.0 / 60.0)
                                        },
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
        let set_level = libc::dlsym(libc::RTLD_DEFAULT, c"SLSTransactionSetWindowLevel".as_ptr());
        let set_sublevel = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"SLSTransactionSetWindowSubLevel".as_ptr(),
        );
        let get_sublevel = libc::dlsym(libc::RTLD_DEFAULT, c"SLSGetWindowSubLevel".as_ptr());
        if [
            create,
            move_window,
            commit,
            order,
            set_level,
            set_sublevel,
            get_sublevel,
        ]
        .iter()
        .any(|p| p.is_null())
        {
            eprintln!("i3osx: direct companion transactions unavailable; using AppKit tracking");
            return None;
        }
        Some(Api {
            create: std::mem::transmute::<*mut c_void, Create>(create),
            move_window: std::mem::transmute::<*mut c_void, Move>(move_window),
            commit: std::mem::transmute::<*mut c_void, Commit>(commit),
            order: std::mem::transmute::<*mut c_void, Order>(order),
            set_level: std::mem::transmute::<*mut c_void, SetLevel>(set_level),
            set_sublevel: std::mem::transmute::<*mut c_void, SetLevel>(set_sublevel),
            get_sublevel: std::mem::transmute::<*mut c_void, GetSublevel>(get_sublevel),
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
    if crate::mission_control::active() {
        // Covers an AppKit update that began before the entry notification.
        if let Some(api) = api() {
            let tx = (api.create)(SLSMainConnectionID());
            if !tx.is_null() {
                for s in Some(ring).into_iter().chain(title) {
                    (api.order)(tx, s.id, 0, 0);
                }
                (api.commit)(tx, 0);
                CFRelease(tx);
            }
        }
        return;
    }
    let mut motion = Motion {
        frame,
        observed: frame,
        ring,
        title,
        moved: false,
        border_visible,
        order_dirty: true,
        revision: REVISION.fetch_add(1, Ordering::Relaxed),
        stack: None,
        ordered_at: None,
    };
    let mut windows = WINDOWS.lock().unwrap();
    if !is_active(owner) {
        rest_owner(owner, &mut motion, false);
    }
    windows.insert(owner, motion);
    drop(windows);
    start_worker();
    wake();
}

pub(crate) fn remove(owner: u32, ring: u32) -> Option<Frame> {
    let mut windows = WINDOWS.lock().unwrap();
    if windows.get(&owner).is_some_and(|m| m.ring.id == ring) {
        let motion = windows.remove(&owner).unwrap();
        unsafe {
            reset_removed_presentation(&motion);
        }
        return motion.moved.then_some(motion.frame);
    }
    None
}

pub(crate) fn suspend(owner: u32) {
    if let Ok(mut windows) = WINDOWS.try_lock() {
        if let Some(motion) = windows.remove(&owner) {
            unsafe {
                reset_removed_presentation(&motion);
            }
        }
    }
}

unsafe fn reset_removed_presentation(motion: &Motion) {
    if !crate::mission_control::active() {
        return;
    }
    if let Some(api) = api() {
        let tx = (api.create)(SLSMainConnectionID());
        if !tx.is_null() {
            for s in Some(motion.ring).into_iter().chain(motion.title) {
                (api.order)(tx, s.id, 0, 0);
                crate::companion_presentation::apply(
                    tx,
                    s,
                    crate::companion_presentation::Transform::normal(motion.frame),
                    1.0,
                );
            }
            (api.commit)(tx, 1);
            CFRelease(tx);
        }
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
    if handled.is_some() && (!is_active(owner) || crate::mission_control::active()) {
        return true;
    }
    if handled.is_some() {
        wake();
    }
    handled.unwrap_or(false)
}

/// Native movement should not wait for the polling thread to be scheduled.
/// Serialize the complete sample/write with that thread so neither can apply
/// an older frame over a newer one. No AppKit or manager access here.
pub(crate) unsafe fn notified_motion(owner: u32) -> bool {
    let revision = match WINDOWS.try_lock() {
        Ok(windows) => windows.get(&owner).map(|m| m.revision),
        Err(_) => {
            wake();
            return true;
        }
    };
    let Some(revision) = revision else {
        return false;
    };
    if !is_active(owner) || crate::mission_control::active() {
        return true;
    }
    let _pool = crate::native::AutoreleasePoolGuard::new();
    if !sample_owner(owner, revision, false) {
        wake();
    }
    WINDOWS
        .try_lock()
        .ok()
        .and_then(|w| w.get(&owner).map(|m| translation_only(m.frame, m.observed)))
        .unwrap_or(true)
}

pub(crate) fn sampled_frame(owner: u32) -> Option<Frame> {
    WINDOWS.try_lock().ok()?.get(&owner).map(|m| m.observed)
}

pub(crate) fn rendered_frame(owner: u32) -> Option<Frame> {
    WINDOWS.lock().unwrap().get(&owner).map(|m| m.frame)
}

pub(crate) fn reorder(owner: u32) -> bool {
    let found = if let Ok(mut windows) = WINDOWS.try_lock() {
        if let Some(motion) = windows.get_mut(&owner) {
            if !is_active(owner) || crate::mission_control::active() {
                motion.order_dirty = true;
                return true;
            }
            // Our own relative ordering can produce another order callback.
            // The active/idle sampler covers native raises during this interval.
            if motion
                .ordered_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(8))
            {
                return true;
            }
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

unsafe fn sample_owner(owner: u32, revision: u64, force_order: bool) -> bool {
    let Ok(_writer) = SAMPLE_WRITER.try_lock() else {
        return false;
    };
    if crate::mission_control::active() || !is_active(owner) {
        return false;
    }
    if PROBE_MODE.load(Ordering::Relaxed) != 0 {
        PROBE_SAMPLES.fetch_add(1, Ordering::Relaxed);
    }
    // Direct bounds/level reads avoid CGWindowListCopyWindowInfo's snapshot
    // construction and occasional full-frame stalls. Public snapshot fallback
    // is retained only for hosts where the optional direct reads fail.
    let Some((frame, level)) = server_state(owner) else {
        return false;
    };
    let Some(stack) = owner_stack(owner, level) else {
        return false;
    };
    let Ok(mut windows) = WINDOWS.try_lock() else {
        return false;
    };
    let Some(motion) = windows.get_mut(&owner).filter(|m| m.revision == revision) else {
        return false;
    };
    if crate::mission_control::active() || !is_active(owner) {
        return false;
    }
    motion.observed = frame;
    let moved = (motion.frame.x - frame.x).abs() > 0.01 || (motion.frame.y - frame.y).abs() > 0.01;
    let translate = translation_only(motion.frame, frame) && moved;
    let order = force_order || moved || motion.order_dirty || motion.stack != Some(stack);
    if translate || order {
        // Position and stacking land together, without a second commit exposing
        // an intermediate frame where the native owner covers its companions.
        let applied = transact(
            translate.then_some(frame),
            order.then_some((owner, motion.border_visible, stack)),
            motion.ring,
            motion.title,
            false,
        );
        if translate && applied {
            motion.frame = frame;
            motion.moved = true;
        }
        motion.order_dirty = !applied;
        if order && applied {
            motion.stack = Some(stack);
            motion.ordered_at = Some(Instant::now());
        }
    }
    true
}

unsafe fn transact(
    frame: Option<Frame>,
    order: Option<(u32, bool, Stack)>,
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
    if let Some((owner, border_visible, stack)) = order {
        // Stay at the owner's window level. Active chrome gets one sublevel
        // of priority; resting chrome matches its owner exactly.
        for surface in Some(ring).into_iter().chain(title) {
            (api.set_level)(transaction, surface.id, stack.level);
            (api.set_sublevel)(transaction, surface.id, stack.sublevel);
        }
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
    owner: u32,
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
            let (_, level) = server_state(owner).ok_or("probe anchor missing")?;
            let stack = owner_stack(owner, level).ok_or("probe stacking API missing")?;
            if !transact(
                Some(frame),
                Some((owner, true, stack)),
                ring,
                Some(title),
                false,
            ) {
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
    other_client: u32,
    bar: u32,
    tabs: u32,
) -> Result<Frame, String> {
    struct Cleanup {
        owner: u32,
        ring: u32,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            PROBE_MODE.store(0, Ordering::Relaxed);
            remove(self.owner, self.ring);
            forget_resting_stack(self.ring);
            wake();
        }
    }
    let _cleanup = Cleanup {
        owner,
        ring: ring.id,
    };
    register(owner, base, ring, Some(title), true);
    activate(Some(owner));
    PROBE_MODE.store(1, Ordering::Relaxed);
    wake();
    let mut last = base;
    for step in 0..16 {
        if step == 8 {
            // No input and no notifications: periodic idle repair must also
            // handle keyboard focus or another app's late stacking changes.
            PROBE_MODE.store(2, Ordering::Relaxed);
        }
        let frame = Frame {
            x: base.x + if (step / 2) % 2 == 0 { 2.0 } else { 4.0 },
            y: base.y + ((step / 2) % 4) as f64 * 2.0,
            ..base
        };
        // This ID is created exclusively by the smoke process, never a user app.
        let api = api().ok_or("stacking transaction API missing")?;
        let tx = (api.create)(SLSMainConnectionID());
        if tx.is_null() {
            return Err("probe stacking transaction missing".into());
        }
        let level = [0, 3, 8, 19][step % 4];
        let sublevel = if step % 2 == 1 { 17 } else { 0 };
        (api.move_window)(tx, owner, NSPoint::new(frame.x, frame.y));
        (api.set_level)(tx, owner, level);
        (api.set_sublevel)(tx, owner, sublevel);
        (api.order)(tx, owner, 1, 0);
        (api.order)(tx, other_client, 1, 0);
        (api.commit)(tx, 1);
        CFRelease(tx);
        let actual = (api.get_sublevel)(SLSMainConnectionID(), owner);
        if actual != sublevel {
            return Err(format!(
                "probe sublevel query failed at step {step}: expected={sublevel} actual={actual}"
            ));
        }
        if step < 8 {
            notified_motion(owner);
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        loop {
            let matches_stack = [ring, title].iter().all(|s| {
                public_server_state(s.id).is_some_and(|(_, l)| l == level)
                    && (api.get_sublevel)(SLSMainConnectionID(), s.id) == sublevel + 1
            });
            if smoke_position(frame, ring, title).is_ok()
                && smoke_order(owner, ring.id, title.id)
                && matches_stack
                && smoke_hierarchy(owner, ring.id, title.id, other_client, bar, tabs)
            {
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
    // Put both simulated clients in ordinary strata, with the other client
    // above the owner. Deactivation must lower our chrome into that stack.
    let api = api().ok_or("stacking transaction API missing")?;
    let tx = (api.create)(SLSMainConnectionID());
    if tx.is_null() {
        return Err("probe inactive stacking transaction missing".into());
    }
    for client in [owner, other_client] {
        (api.set_level)(tx, client, 0);
        (api.set_sublevel)(tx, client, 17);
        (api.order)(tx, client, 1, 0);
    }
    (api.commit)(tx, 1);
    CFRelease(tx);
    // Real input is ignored in probe mode. An inactive registry must stop
    // querying owners, while reactivation resumes without rebuilding surfaces.
    activate(None);
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        let strata = [ring, title].iter().all(|s| {
            public_server_state(s.id).is_some_and(|(_, level)| level == 0)
                && (api.get_sublevel)(SLSMainConnectionID(), s.id) == 17
        });
        let relative = matches!(
            smoke_target_ranks(&[owner, ring.id, title.id, other_client]).as_slice(),
            [Some(o), Some(r), Some(t), Some(c)] if c < r && r < t && t < o
        );
        if strata && relative {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "inactive chrome did not return immediately above its owner: strata={strata} ranks={:?} levels={:?} sublevels={:?}",
                smoke_target_ranks(&[owner, ring.id, title.id, other_client]),
                [owner, ring.id, title.id, other_client]
                    .map(|id| public_server_state(id).map(|(_, l)| l)),
                [owner, ring.id, title.id, other_client]
                    .map(|id| (api.get_sublevel)(SLSMainConnectionID(), id))
            ));
        }
        // Resting transitions deliberately reconcile through AppKit on main;
        // unlike the 16 gesture/idle samples, allow its presentation to settle.
        use cocoa::base::id;
        use objc::{class, msg_send, sel, sel_impl};
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, updateWindows];
        let run_loop: id = msg_send![class!(NSRunLoop), currentRunLoop];
        let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.005_f64];
        let _: () = msg_send![run_loop, runUntilDate: until];
    }
    std::thread::sleep(Duration::from_millis(10));
    let before = PROBE_SAMPLES.load(Ordering::Relaxed);
    follow(owner);
    reorder(owner);
    std::thread::sleep(Duration::from_millis(40));
    if PROBE_SAMPLES.load(Ordering::Relaxed) != before {
        return Err("inactive owner continued being sampled".into());
    }
    activate(Some(owner));
    let deadline = Instant::now() + Duration::from_millis(250);
    while PROBE_SAMPLES.load(Ordering::Relaxed) == before {
        if Instant::now() >= deadline {
            return Err("reactivation did not resume tracking".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let fade_available = crate::companion_presentation::available();
    let fade_ring = Surface {
        dx: -2.0,
        dy: -24.0,
        ..ring
    };
    let fade_title = Surface {
        dx: 0.0,
        dy: -22.0,
        ..title
    };
    let owner_surface = Surface {
        id: owner,
        dx: 0.0,
        dy: 0.0,
    };
    let transform = crate::companion_presentation::probe_transform();
    if fade_available {
        // This is our empty probe owner, never an application window. Exercise
        // the same fade on an inactive owner and nonzero ring/title offsets.
        activate(None);
        let mut windows = WINDOWS.lock().unwrap();
        let motion = windows
            .get_mut(&owner)
            .ok_or("overview probe registration missing")?;
        motion.ring = fade_ring;
        motion.title = Some(fade_title);
        let tx = (api.create)(SLSMainConnectionID());
        if tx.is_null() {
            return Err("overview probe transaction missing".into());
        }
        crate::companion_presentation::apply(tx, owner_surface, transform, 1.0);
        for surface in [fade_ring, fade_title] {
            (api.move_window)(
                tx,
                surface.id,
                NSPoint::new(last.x + surface.dx, last.y + surface.dy),
            );
        }
        (api.commit)(tx, 1);
        CFRelease(tx);
    }
    crate::mission_control::set_active(true);
    let result: Result<(), String> = (|| {
        if fade_available {
            let deadline = Instant::now() + Duration::from_millis(150);
            while ![fade_ring, fade_title]
                .iter()
                .all(|s| crate::companion_presentation::smoke_matches(*s, transform, 0.01..=0.99))
            {
                if Instant::now() >= deadline {
                    return Err("overview did not fade transformed inactive companions".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            // Overview animation may only change presentation; model bounds
            // deliberately stay fixed throughout this movement.
            let moved = crate::companion_presentation::moved_probe_transform();
            let tx = (api.create)(SLSMainConnectionID());
            if tx.is_null() {
                return Err("overview moving probe transaction missing".into());
            }
            crate::companion_presentation::apply(tx, owner_surface, moved, 1.0);
            (api.commit)(tx, 1);
            CFRelease(tx);
            while ![fade_ring, fade_title]
                .iter()
                .all(|s| crate::companion_presentation::smoke_matches(*s, moved, 0.01..=0.99))
            {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "fading companions did not follow the moving owner: target={moved:?} owner-direct={:?} observed={:?} ring-direct={:?} title-direct={:?} ring-public={:?} title-public={:?} fading={}",
                        crate::window_events::live_bounds(owner),
                        sampled_frame(owner),
                        crate::window_events::live_bounds(ring.id),
                        crate::window_events::live_bounds(title.id),
                        server_bounds(ring.id),
                        server_bounds(title.id),
                        overview_fading()
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let owner_rect = server_bounds(owner).ok_or("transformed owner snapshot missing")?;
            for surface in [fade_ring, fade_title] {
                let rect =
                    server_bounds(surface.id).ok_or("transformed companion snapshot missing")?;
                if (rect.x - owner_rect.x - surface.dx / 2.0).abs() > 1.1
                    || (rect.y - owner_rect.y - surface.dy / 2.0).abs() > 1.1
                {
                    return Err(format!(
                        "transformed public snapshot alignment diverged: owner={owner_rect:?} companion={rect:?}"
                    ));
                }
            }
        }
        let deadline = Instant::now() + Duration::from_millis(350);
        while smoke_ranks(owner, ring.id, title.id)[..2]
            .iter()
            .any(Option::is_some)
        {
            if Instant::now() >= deadline {
                return Err("Mission Control left companions ordered in".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let before = PROBE_SAMPLES.load(Ordering::Relaxed);
        follow(owner);
        reorder(owner);
        std::thread::sleep(Duration::from_millis(40));
        if PROBE_SAMPLES.load(Ordering::Relaxed) != before {
            return Err("Mission Control continued sampling owners".into());
        }
        if smoke_ranks(owner, ring.id, title.id)[..2]
            .iter()
            .any(Option::is_some)
        {
            return Err("Mission Control callbacks resurrected companions".into());
        }
        Ok(())
    })();
    if fade_available {
        let tx = (api.create)(SLSMainConnectionID());
        if !tx.is_null() {
            crate::companion_presentation::apply(
                tx,
                owner_surface,
                crate::companion_presentation::Transform::normal(last),
                1.0,
            );
            (api.commit)(tx, 1);
            CFRelease(tx);
        }
    }
    crate::mission_control::set_active(false);
    result?;
    activate(Some(owner));
    let deadline = Instant::now() + Duration::from_millis(250);
    while !smoke_order(owner, ring.id, title.id) {
        if Instant::now() >= deadline {
            return Err("Mission Control exit did not restore companions".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if fade_available {
        let identity = crate::companion_presentation::Transform::normal(last);
        if ![fade_ring, fade_title]
            .iter()
            .all(|s| crate::companion_presentation::smoke_matches(*s, identity, 0.99..=1.0))
        {
            return Err("overview exit did not restore companion transform/opacity".into());
        }
        // Cancelling overview before the fade deadline must not leave a timer
        // able to hide the restored surfaces later.
        crate::mission_control::set_active(true);
        std::thread::sleep(Duration::from_millis(20));
        crate::mission_control::set_active(false);
        std::thread::sleep(Duration::from_millis(200));
        if overview_fading()
            || !smoke_order(owner, ring.id, title.id)
            || ![fade_ring, fade_title]
                .iter()
                .all(|s| crate::companion_presentation::smoke_matches(*s, identity, 0.99..=1.0))
        {
            return Err("interrupted overview fade hid or dimmed restored companions".into());
        }
    }
    Ok(last)
}

unsafe fn smoke_order(owner: u32, ring: u32, title: u32) -> bool {
    matches!(smoke_ranks(owner, ring, title), [Some(r),Some(t),Some(o)] if r<o && t<o)
}

unsafe fn smoke_ranks(owner: u32, ring: u32, title: u32) -> [Option<isize>; 3] {
    let ranks = smoke_target_ranks(&[ring, title, owner]);
    [ranks[0], ranks[1], ranks[2]]
}

unsafe fn smoke_hierarchy(
    owner: u32,
    ring: u32,
    title: u32,
    other: u32,
    bar: u32,
    tabs: u32,
) -> bool {
    match smoke_target_ranks(&[owner, ring, title, other, bar, tabs]).as_slice() {
        [Some(o), Some(r), Some(t), Some(c), Some(b), Some(a)] => {
            // Synthetic system UI is above chrome AND top tabs; the status
            // bar intentionally retains its previous high placement.
            b < c && c < r && c < t && c < a && r < o && t < o
        }
        _ => false,
    }
}

unsafe fn smoke_target_ranks(targets: &[u32]) -> Vec<Option<isize>> {
    // Only the on-screen list guarantees front-to-back ordering. These are
    // transparent, empty probe panels, with no pixels or user interaction.
    let list = crate::native::CGWindowListCopyWindowInfo(1, 0);
    if list.is_null() {
        return vec![None; targets.len()];
    }
    let mut ranks = vec![None; targets.len()];
    for index in 0..crate::native::CFArrayGetCount(list) {
        let info = crate::native::CFArrayGetValueAtIndex(list, index) as cocoa::base::id;
        if let Some(id) = crate::native::nsdict_i64(info, "kCGWindowNumber") {
            for (slot, target) in targets.iter().enumerate() {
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
    // Probe assertions independently observe public server snapshots, rather
    // than validating the motion writer with its own optimized read path.
    public_server_state(window).map(|(frame, _)| frame)
}

unsafe fn server_state(window: u32) -> Option<(Frame, i32)> {
    if let Some(state) =
        crate::window_events::live_bounds(window).zip(crate::window_events::live_level(window))
    {
        return Some(state);
    }
    public_server_state(window)
}

unsafe fn public_server_state(window: u32) -> Option<(Frame, i32)> {
    use cocoa::base::id;
    let list = crate::native::CGWindowListCopyWindowInfo(1 << 3, window);
    if list.is_null() {
        return None;
    }
    let result = if crate::native::CFArrayGetCount(list) > 0 {
        let info = crate::native::CFArrayGetValueAtIndex(list, 0) as id;
        crate::native::nsdict_bounds(info, "kCGWindowBounds").zip(
            crate::native::nsdict_i64(info, "kCGWindowLayer")
                .and_then(|level| i32::try_from(level).ok()),
        )
    } else {
        None
    };
    CFRelease(list as CFTypeRef);
    result.filter(|(f, _)| {
        [f.x, f.y, f.width, f.height].iter().all(|v| v.is_finite())
            && f.width > 0.0
            && f.height > 0.0
    })
}

/// Read-only comparison on an existing owner. These are API-call durations,
/// not a compositor/visual benchmark; the user may continue moving the window.
pub(crate) unsafe fn smoke_read_paths(owner: u32) -> String {
    let mut direct = Vec::new();
    let mut public = Vec::new();
    for _ in 0..32 {
        let start = Instant::now();
        if crate::window_events::live_bounds(owner)
            .zip(crate::window_events::live_level(owner))
            .is_some()
        {
            direct.push(start.elapsed().as_secs_f64() * 1e6);
        }
        let start = Instant::now();
        if public_server_state(owner).is_some() {
            public.push(start.elapsed().as_secs_f64() * 1e6);
        }
    }
    let summary = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        if values.is_empty() {
            return "unavailable".to_string();
        }
        format!(
            "n={} p50={:.1} p95={:.1} max={:.1}",
            values.len(),
            values[values.len() / 2],
            values[(values.len() * 95 / 100).min(values.len() - 1)],
            values[values.len() - 1]
        )
    };
    format!(
        "motion-read-us direct=[{}] public-snapshot=[{}] scope=read-only-not-visual",
        summary(direct),
        summary(public)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_focus_survives_drag_and_mouse_up_until_fresh_native_confirmation() {
        confirm_native_focus(Some(7));
        assert_eq!(presentation_owner(Some(7)), Some(7));
        interact(Some(9));
        assert_eq!(presentation_owner(Some(7)), Some(9));
        focus(Some(10));
        assert!(is_active(9));
        assert!(!is_active(10));
        release_interaction();
        assert!(is_active(9));
        assert_eq!(presentation_owner(Some(7)), Some(9));
        focus(Some(7)); // queued paint with the old cached native focus
        assert!(is_active(9));
        release_interaction(); // a second release timer must not reset it
        assert!(is_active(9));
        confirm_native_focus(Some(10));
        assert!(is_active(10));
        assert_eq!(presentation_owner(Some(10)), Some(10));
        interact(Some(10));
        invalidate_focus();
        assert!(!is_active(10));
        assert_eq!(presentation_owner(Some(10)), None);
        focus(Some(10)); // stale paint after app deactivation
        release_interaction();
        assert!(!is_active(10));
        confirm_native_focus(Some(7));
        assert!(is_active(7));
        focus(None);
        assert!(!is_active(10));
    }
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
                stack: None,
                ordered_at: None,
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
