//! Dock AX notifications plus WindowServer's early Expose notification.
//! Only our presentation is hidden; window/group state is retained.
use crate::native::*;
use cocoa::base::{id, nil};
use cocoa::foundation::NSString;
use core_foundation::base::{CFRelease, CFTypeRef};
use libc::c_void;
use objc::{class, msg_send, sel, sel_impl};
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static AX_CONFIRMED: AtomicBool = AtomicBool::new(false);
static EXIT_OBSERVED: AtomicBool = AtomicBool::new(false);
static ENTERED: Mutex<Option<Instant>> = Mutex::new(None);
thread_local! {
    static DOCK: RefCell<Option<(i32, AXObserverRef, AXUIElementRef)>> = const { RefCell::new(None) };
    static MISSING_SCENE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub(crate) fn enter() {
    set_active(true);
}

pub(crate) fn set_active(value: bool) {
    if ACTIVE.swap(value, Ordering::AcqRel) == value {
        return;
    }
    *ENTERED.lock().unwrap() = value.then(Instant::now);
    if !value {
        AX_CONFIRMED.store(false, Ordering::Release);
    }
    // Serializes against in-flight server movement, without waiting for AppKit.
    unsafe {
        crate::companion_motion::mission_control_changed(value);
    }
    unsafe {
        dispatch_async_f(
            std::ptr::addr_of!(_dispatch_main_q).cast_mut(),
            std::ptr::null_mut(),
            deliver,
        );
    }
}

pub(crate) fn fade_finished() {
    unsafe {
        dispatch_async_f(
            std::ptr::addr_of!(_dispatch_main_q).cast_mut(),
            std::ptr::null_mut(),
            deliver_fade_finished,
        );
    }
}

extern "C" fn deliver_fade_finished(_: *mut c_void) {
    crate::events::with_manager(|manager| unsafe {
        manager.mission_control_fade_finished();
    });
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}
extern "C" fn deliver(_: *mut c_void) {
    crate::events::with_manager(|manager| unsafe {
        manager.mission_control_changed();
    });
}

fn notification_state(name: &str) -> Option<bool> {
    match name {
        "AXExposeShowAllWindows" | "AXExposeShowFrontWindows" | "AXExposeShowDesktop" => Some(true),
        "AXExposeExit" => Some(false),
        _ => None,
    }
}

unsafe extern "C" fn notification(
    _: AXObserverRef,
    _: AXUIElementRef,
    name: core_foundation::string::CFStringRef,
    _: *mut c_void,
) {
    if let Some(value) = cf_string_to_string(name)
        .as_deref()
        .and_then(notification_state)
    {
        if value {
            AX_CONFIRMED.store(EXIT_OBSERVED.load(Ordering::Acquire), Ordering::Release);
        }
        set_active(value);
    }
}

pub(crate) unsafe fn install() {
    let bundle = NSString::alloc(nil).init_str("com.apple.dock");
    let apps: id =
        msg_send![class!(NSRunningApplication), runningApplicationsWithBundleIdentifier: bundle];
    let _: () = msg_send![bundle, release];
    let count: usize = msg_send![apps, count];
    if count == 0 {
        return;
    }
    let app: id = msg_send![apps, objectAtIndex: 0_usize];
    let pid: i32 = msg_send![app, processIdentifier];
    DOCK.with(|dock| {
        let mut dock = dock.borrow_mut();
        if dock.as_ref().is_some_and(|(old, _, _)| *old == pid) {
            return;
        }
        if let Some((_, observer, app)) = dock.take() {
            let mode = ax_string("kCFRunLoopCommonModes");
            CFRunLoopRemoveSource(
                CFRunLoopGetMain(),
                AXObserverGetRunLoopSource(observer),
                mode,
            );
            CFRelease(observer as CFTypeRef);
            CFRelease(app as CFTypeRef);
            set_active(false);
        }
        let app = AXUIElementCreateApplication(pid);
        let mut observer = std::ptr::null();
        if AXObserverCreate(pid, notification, &mut observer) != 0 || observer.is_null() {
            CFRelease(app as CFTypeRef);
            return;
        }
        let mut accepted = 0;
        for name in [
            "AXExposeShowAllWindows",
            "AXExposeShowFrontWindows",
            "AXExposeShowDesktop",
            "AXExposeExit",
        ] {
            let ok =
                AXObserverAddNotification(observer, app, ax_string(name), std::ptr::null_mut())
                    == 0;
            if name == "AXExposeExit" {
                EXIT_OBSERVED.store(ok, Ordering::Release);
            }
            accepted += i32::from(ok);
        }
        eprintln!("i3osx: Mission Control Dock notifications registered={accepted}/4");
        if accepted == 0 {
            CFRelease(observer as CFTypeRef);
            CFRelease(app as CFTypeRef);
            return;
        }
        CFRunLoopAddSource(
            CFRunLoopGetMain(),
            AXObserverGetRunLoopSource(observer),
            ax_string("kCFRunLoopCommonModes"),
        );
        *dock = Some((pid, observer, app));
        // Starting the service inside Mission Control must not create chrome.
        if dock_scene_visible(pid) {
            enter();
        }
    });
}

unsafe fn dock_scene_visible(pid: i32) -> bool {
    let list = CGWindowListCopyWindowInfo(1, 0);
    if list.is_null() {
        return false;
    }
    let visible = (0..CFArrayGetCount(list)).any(|index| {
        let info = CFArrayGetValueAtIndex(list, index) as id;
        nsdict_i64(info, "kCGWindowOwnerPID") == Some(pid as i64)
            && nsdict_i64(info, "kCGWindowLayer") == Some(18)
    });
    CFRelease(list as CFTypeRef);
    visible
}

/// Fallback for the early server event, which can precede Dock AX delivery.
/// Only polls the scene while awaiting an AX-confirmed overview/exit.
pub(crate) unsafe fn poll() {
    install();
    if !active()
        || AX_CONFIRMED.load(Ordering::Acquire)
        || ENTERED
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() < Duration::from_millis(200))
    {
        return;
    }
    let visible = DOCK.with(|dock| {
        dock.borrow()
            .as_ref()
            .is_some_and(|(pid, _, _)| dock_scene_visible(*pid))
    });
    MISSING_SCENE.with(|missing| {
        missing.set(if visible {
            0
        } else {
            missing.get().saturating_add(1)
        });
        if missing.get() >= 2 {
            missing.set(0);
            set_active(false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dock_modes_suppress_until_explicit_exit() {
        for name in [
            "AXExposeShowAllWindows",
            "AXExposeShowFrontWindows",
            "AXExposeShowDesktop",
        ] {
            assert_eq!(notification_state(name), Some(true));
        }
        assert_eq!(notification_state("AXExposeExit"), Some(false));
        assert_eq!(notification_state("AXFocusedWindowChanged"), None);
    }
}
