use crate::config::{config_path, ensure_app_files};
use crate::manager::WindowManager;
use crate::model::SplitOrientation;
use crate::native::*;

use block::ConcreteBlock;
use cocoa::appkit::NSApplication;
use cocoa::base::{NO, YES, id, nil};
use cocoa::foundation::NSString;
use core_foundation::base::{CFRelease, CFRetain, CFTypeRef};
use core_foundation::string::CFStringRef;
use libc::{c_long, c_void, pid_t};
use objc::declare::ClassDecl;
use objc::runtime::{Object, Sel};
use objc::{class, msg_send, sel, sel_impl};
use std::cell::{Cell, RefCell};
use std::env;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

static TERMINATE_REQUESTED: AtomicBool = AtomicBool::new(false);
extern "C" fn request_termination(_: libc::c_int) {
    TERMINATE_REQUESTED.store(true, Ordering::Relaxed);
}

pub(crate) const LEFT_KEY_CODE: u16 = 123;
pub(crate) const RIGHT_KEY_CODE: u16 = 124;
pub(crate) const RETURN_KEY_CODE: u16 = 36;
pub(crate) const F_KEY_CODE: u16 = 3;
pub(crate) const H_KEY_CODE: u16 = 4;
pub(crate) const R_KEY_CODE: u16 = 15;
pub(crate) const T_KEY_CODE: u16 = 17;
pub(crate) const V_KEY_CODE: u16 = 9;
pub(crate) const G_KEY_CODE: u16 = 5;

pub(crate) const CARBON_SHIFT_KEY: u32 = 1 << 9;
pub(crate) const CARBON_CONTROL_KEY: u32 = 1 << 12;
pub(crate) const CARBON_OPTION_KEY: u32 = 1 << 11;
pub(crate) const CARBON_COMMAND_KEY: u32 = 1 << 8;
pub(crate) const CARBON_HYPER_MASK: u32 =
    CARBON_CONTROL_KEY | CARBON_OPTION_KEY | CARBON_COMMAND_KEY;
pub(crate) const CARBON_HYPER_SHIFT_MASK: u32 = CARBON_HYPER_MASK | CARBON_SHIFT_KEY;
pub(crate) const HOTKEY_SIGNATURE: u32 = 0x69336f73; // 'i3os'
pub(crate) const HOTKEY_FOCUS_LEFT: u32 = 1;
pub(crate) const HOTKEY_FOCUS_RIGHT: u32 = 2;
pub(crate) const HOTKEY_SHIFT_FOCUS_LEFT: u32 = 3;
pub(crate) const HOTKEY_SHIFT_FOCUS_RIGHT: u32 = 4;
pub(crate) const HOTKEY_TOGGLE_GHOSTTY: u32 = 5;
pub(crate) const HOTKEY_RELOAD: u32 = 6;
pub(crate) const HOTKEY_TOGGLE_FLOATING: u32 = 7;
pub(crate) const HOTKEY_SPLIT_VERTICAL: u32 = 8;
pub(crate) const HOTKEY_SPLIT_HORIZONTAL: u32 = 9;
pub(crate) const HOTKEY_SPLIT_TOGGLE: u32 = 10;
pub(crate) const HOTKEY_SPLIT_OFF: u32 = 11;
pub(crate) const HOTKEY_FLOATING_JOIN: u32 = 12;
pub(crate) const HOTKEY_FLOATING_LEAVE: u32 = 13;
const SPACE_CHANGE_EVENT_SETTLE_DELAY: f64 = 0.016;
const SPLIT_RESIZE_POLL_INTERVAL: f64 = 1.0 / 240.0;
const EXTERNAL_DRAG_RELEASE_POLL_INTERVAL: f64 = 1.0 / 120.0;
const EXTERNAL_DRAG_SETTLEMENT_POLL_INTERVAL: f64 = 1.0 / 60.0;
const EXTERNAL_DRAG_SETTLEMENT_POLL_ATTEMPTS: u8 = 45;
const SCREEN_TOPOLOGY_POLL_INTERVAL: f64 = 1.0 / 60.0;
const SCREEN_TOPOLOGY_POLL_ATTEMPTS: u8 = 60;
const SCREEN_TOPOLOGY_STABLE_SAMPLES: u8 = 2;
const SPACE_CHANGE_EVENT_RECHECK_ATTEMPTS: u8 = 27;
const SPACE_CHANGE_FALLBACK_DELAYS: [f64; 2] = [0.2, 0.45];
// A launching app may not have registered with the accessibility server yet when the
// workspace launch notification arrives; retry attaching its AXWindowCreated observer
// until the app is reachable so its first window is tiled the moment it appears.
const APP_OBSERVER_ATTACH_DELAYS: [f64; 5] = [0.1, 0.25, 0.5, 1.0, 2.0];
thread_local! {
    pub(crate) static MANAGER: RefCell<Option<WindowManager>> = const { RefCell::new(None) };
    static SPACE_CHANGE_RECHECK_GENERATION: Cell<Option<u64>> = const { Cell::new(None) };
    static SPLIT_RESIZE_POLL_TIMER: Cell<id> = const { Cell::new(nil) };
    static EXTERNAL_DRAG_RELEASE_POLL_TIMER: Cell<id> = const { Cell::new(nil) };
    static DECORATION_TRACKING_TIMER: Cell<id> = const { Cell::new(nil) };
    static FOCUS_RECONCILE_TIMER: Cell<id> = const { Cell::new(nil) };
    static LAST_FOCUS_EVENT: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    static EXTERNAL_DRAG_SETTLEMENT_POLL_TIMER: Cell<id> = const { Cell::new(nil) };
    static EXTERNAL_DRAG_SETTLEMENT_ATTEMPTS_REMAINING: Cell<u8> = const { Cell::new(0) };
    static SCREEN_PARAMETERS_CHANGE_PENDING: Cell<bool> = const { Cell::new(false) };
    static SCREEN_TOPOLOGY_POLL_TIMER: Cell<id> = const { Cell::new(nil) };
    static SCREEN_TOPOLOGY_POLL_ATTEMPTS_REMAINING: Cell<u8> = const { Cell::new(0) };
    static SCREEN_TOPOLOGY_STABLE_STREAK: Cell<u8> = const { Cell::new(0) };
    static LAST_SCREEN_TOPOLOGY: RefCell<Option<DisplayTopologyFingerprint>> = const { RefCell::new(None) };
}

fn mark_screen_parameters_changed() {
    SCREEN_PARAMETERS_CHANGE_PENDING.with(|pending| pending.set(true));
}

pub(crate) fn take_screen_parameters_change_pending() -> bool {
    SCREEN_PARAMETERS_CHANGE_PENDING.with(|pending| pending.replace(false))
}

fn next_screen_topology_streak(
    previous: Option<&DisplayTopologyFingerprint>,
    current: &DisplayTopologyFingerprint,
    streak: u8,
) -> u8 {
    if previous == Some(current) {
        streak.saturating_add(1)
    } else {
        1
    }
}

/// Immediate callbacks must not re-enter a manager operation or schedule expensive
/// discovery merely because a synchronous WindowServer/AX call is still in flight.
pub(crate) fn try_with_manager<F>(f: F) -> bool
where
    F: FnOnce(&mut WindowManager),
{
    MANAGER.with(|manager| {
        let Ok(mut borrowed) = manager.try_borrow_mut() else {
            return false;
        };
        let Some(manager) = borrowed.as_mut() else {
            return false;
        };
        f(manager);
        true
    })
}

pub(crate) fn with_manager<F>(f: F) -> bool
where
    F: FnOnce(&mut WindowManager),
{
    MANAGER.with(|manager| {
        let Ok(mut borrowed) = manager.try_borrow_mut() else {
            // Native AX calls can synchronously re-enter this callback. Coalesce the missed event
            // onto the next run loop instead of losing focus/layout reconciliation.
            unsafe { schedule_refresh_next_run_loop() };
            return false;
        };
        let Some(manager) = borrowed.as_mut() else {
            return false;
        };
        f(manager);
        true
    })
}

#[cfg(test)]
mod immediate_manager_tests {
    use super::*;

    #[test]
    fn immediate_callback_defers_when_manager_is_already_borrowed() {
        MANAGER.with(|manager| {
            let _active_operation = manager.borrow_mut();
            assert!(!try_with_manager(|_| panic!("must not re-enter manager")));
        });
        assert!(!try_with_manager(|_| panic!("must not use absent manager")));
    }
}

pub(crate) unsafe extern "C" fn ax_observer_callback(
    _: AXObserverRef,
    element: AXUIElementRef,
    notification: CFStringRef,
    _: *mut c_void,
) {
    unsafe {
        let notification = cf_string_to_string(notification);
        let space_focus_notification = notification
            .as_deref()
            .is_some_and(is_space_change_focus_notification);
        let control_focus_notification =
            notification.as_deref() == Some("AXFocusedUIElementChanged");
        let focus_notification = space_focus_notification || control_focus_notification;
        if focus_notification {
            let mut pid = 0;
            if AXUIElementGetPid(element, &mut pid) == 0 && frontmost_application_pid() != Some(pid)
            {
                return;
            }
        }
        if space_focus_notification {
            schedule_pending_fullscreen_space_change_recheck();
        }

        let geometry_notification = matches!(
            notification.as_deref(),
            Some("AXWindowMoved" | "AXWindowResized")
        );
        let title_notification = notification.as_deref() == Some("AXTitleChanged");
        let destroyed_notification = notification.as_deref() == Some("AXUIElementDestroyed");
        match notification.as_deref() {
            Some("AXWindowMiniaturized") => {
                if let Some(id) = native_window_id(element) {
                    crate::window_events::owner_leaving(id);
                }
            }
            Some("AXWindowDeminiaturized") => {
                if let Some(id) = native_window_id(element) {
                    crate::window_events::owner_restored(id);
                }
            }
            _ => {}
        }
        if geometry_notification && managed_ax_geometry_write_active() {
            // Automated writes already own a persistent target and post-batch verification.
            // Suppress only their synchronous callbacks so they cannot trigger full discovery.
            return;
        }
        let mut refresh_needed = true;
        let manager_reached = with_manager(|manager| {
            if focus_notification {
                // Paint cached focus now. Reconcile discovery only after the
                // switch sequence settles, keeping it out of rapid Cmd-Tab.
                let handled = manager.handle_focus_changed(element);
                if handled {
                    if space_focus_notification {
                        schedule_focus_reconciliation();
                    }
                    refresh_needed = false;
                    return;
                }
            }
            if title_notification && manager.handle_title_changed(element) {
                refresh_needed = false;
                return;
            }
            if destroyed_notification {
                manager.handle_window_destroyed(element);
                return;
            }
            if geometry_notification && manager.decoration_geometry_changed(element) {
                if manager.external_window_drag_active() {
                    manager.observe_external_window_drag_geometry();
                }
                refresh_needed = false;
                return;
            }
            if geometry_notification && manager.external_window_drag_settlement_pending() {
                manager.finish_external_window_drag_settlement();
                return;
            }
            if geometry_notification && manager.external_window_drag_active() {
                manager.observe_external_window_drag_geometry();
                refresh_needed = false;
                return;
            }
            if manager.split_resize_active() {
                if geometry_notification {
                    manager.confirm_split_resize_dragged_window(element);
                }
                refresh_needed = false;
                return;
            }
            if geometry_notification && manager.geometry_notification_matches_cached(element) {
                refresh_needed = false;
            }
        });
        if !manager_reached && destroyed_notification {
            schedule_destroyed_window_reconciliation(element);
        } else if refresh_needed {
            if focus_notification {
                schedule_focus_reconciliation();
            } else {
                schedule_refresh_next_run_loop();
            }
        }
    }
}

unsafe fn schedule_destroyed_window_reconciliation(element: AXUIElementRef) {
    CFRetain(element as CFTypeRef);
    let block = ConcreteBlock::new(move |_: id| {
        with_manager(|manager| unsafe { manager.handle_window_destroyed(element) });
        unsafe {
            CFRelease(element as CFTypeRef);
            schedule_refresh_next_run_loop();
        }
    })
    .copy();
    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: 0.0_f64
        repeats: NO
        block: &*block
    ];
}

fn is_space_change_focus_notification(notification: &str) -> bool {
    matches!(
        notification,
        "AXFocusedWindowChanged" | "AXMainWindowChanged"
    )
}

extern "C" fn tab_clicked(_: &Object, _: Sel, sender: id) {
    unsafe {
        let index: c_long = msg_send![sender, tag];
        eprintln!("i3osx: tab {} clicked", index);
        with_manager(|manager| {
            if index >= 0 && (index as usize) < manager.windows.len() {
                manager.focus_window(index as usize);
            }
        });
    }
}

pub(crate) unsafe fn tab_click_target() -> id {
    static mut TARGET: id = nil;
    if TARGET != nil {
        return TARGET;
    }

    let superclass = class!(NSObject);
    let mut decl = ClassDecl::new("I3OsxTabClickTarget", superclass)
        .expect("I3OsxTabClickTarget should only be registered once");
    decl.add_method(
        sel!(tabClicked:),
        tab_clicked as extern "C" fn(&Object, Sel, id),
    );
    let class = decl.register();
    TARGET = msg_send![class, new];
    TARGET
}

extern "C" fn status_restart(_: &Object, _: Sel, _: id) {
    unsafe {
        // Release the preference ownership lock before the replacement process starts.
        with_manager(|manager| manager.stop_management());
        match env::current_exe().and_then(|exe| Command::new(exe).spawn().map(|_| ())) {
            Ok(()) => {
                eprintln!("i3osx: restarting");
                let app = NSApplication::sharedApplication(nil);
                let _: () = msg_send![app, terminate: nil];
            }
            Err(error) => eprintln!("i3osx: failed to restart: {}", error),
        }
    }
}

extern "C" fn status_stop(_: &Object, _: Sel, _: id) {
    unsafe {
        with_manager(|manager| manager.stop_management());
    }
}

extern "C" fn status_open_config(_: &Object, _: Sel, _: id) {
    ensure_app_files();
    let path = config_path();
    match Command::new("open").arg(&path).spawn() {
        Ok(_) => eprintln!("i3osx: opened config {}", path.display()),
        Err(error) => eprintln!("i3osx: failed to open config {}: {}", path.display(), error),
    }
}

extern "C" fn status_reload_config(_: &Object, _: Sel, _: id) {
    with_manager(|manager| unsafe {
        manager.reload_config();
        manager.refresh();
    });
}

extern "C" fn status_dump_window_diagnostics(_: &Object, _: Sel, _: id) {
    with_manager(|manager| unsafe { manager.dump_window_diagnostics() });
}

pub(crate) unsafe fn status_menu_target() -> id {
    static mut TARGET: id = nil;
    if TARGET != nil {
        return TARGET;
    }

    let superclass = class!(NSObject);
    let mut decl = ClassDecl::new("I3OsxStatusMenuTarget", superclass)
        .expect("I3OsxStatusMenuTarget should only be registered once");
    decl.add_method(
        sel!(restart:),
        status_restart as extern "C" fn(&Object, Sel, id),
    );
    decl.add_method(sel!(stop:), status_stop as extern "C" fn(&Object, Sel, id));
    decl.add_method(
        sel!(openConfig:),
        status_open_config as extern "C" fn(&Object, Sel, id),
    );
    decl.add_method(
        sel!(reloadConfig:),
        status_reload_config as extern "C" fn(&Object, Sel, id),
    );
    decl.add_method(
        sel!(dumpWindowDiagnostics:),
        status_dump_window_diagnostics as extern "C" fn(&Object, Sel, id),
    );
    let class = decl.register();
    TARGET = msg_send![class, new];
    TARGET
}

pub(crate) unsafe fn install_status_item() {
    static mut STATUS_ITEM: id = nil;
    if STATUS_ITEM != nil {
        return;
    }

    let status_bar: id = msg_send![class!(NSStatusBar), systemStatusBar];
    let item: id = msg_send![status_bar, statusItemWithLength: -1.0_f64];
    let button: id = msg_send![item, button];
    if button != nil {
        let _: () = msg_send![button, setTitle: NSString::alloc(nil).init_str("i3")];
    }

    let menu: id = msg_send![class!(NSMenu), alloc];
    let menu: id = msg_send![menu, initWithTitle: NSString::alloc(nil).init_str("i3osx")];
    add_status_menu_item(menu, "Restart", sel!(restart:));
    add_status_menu_item(menu, "Stop", sel!(stop:));
    let separator: id = msg_send![class!(NSMenuItem), separatorItem];
    let _: () = msg_send![menu, addItem: separator];
    add_status_menu_item(menu, "Open Config", sel!(openConfig:));
    add_status_menu_item(menu, "Reload Config", sel!(reloadConfig:));
    add_status_menu_item(
        menu,
        "Dump Window Diagnostics",
        sel!(dumpWindowDiagnostics:),
    );
    let _: () = msg_send![item, setMenu: menu];

    STATUS_ITEM = item;
}

pub(crate) unsafe fn add_status_menu_item(menu: id, title: &str, action: Sel) {
    let empty = NSString::alloc(nil).init_str("");
    let menu_item: id = msg_send![class!(NSMenuItem), alloc];
    let menu_item: id = msg_send![
        menu_item,
        initWithTitle: NSString::alloc(nil).init_str(title)
        action: action
        keyEquivalent: empty
    ];
    let _: () = msg_send![menu_item, setTarget: status_menu_target()];
    let _: () = msg_send![menu, addItem: menu_item];
}
pub(crate) unsafe fn install_hotkeys() {
    let mut event_type = EventTypeSpec {
        eventClass: K_EVENT_CLASS_KEYBOARD,
        eventKind: K_EVENT_HOT_KEY_PRESSED,
    };
    let status = InstallEventHandler(
        GetApplicationEventTarget(),
        carbon_hotkey_handler,
        1,
        &mut event_type,
        ptr::null_mut(),
        ptr::null_mut(),
    );
    eprintln!("i3osx: Carbon hotkey handler status={}", status);

    register_hotkey(
        HOTKEY_FOCUS_LEFT,
        LEFT_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-Left",
    );
    register_hotkey(
        HOTKEY_FOCUS_RIGHT,
        RIGHT_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-Right",
    );
    register_hotkey(
        HOTKEY_SHIFT_FOCUS_LEFT,
        LEFT_KEY_CODE as u32,
        CARBON_HYPER_SHIFT_MASK,
        "Hyper-Shift-Left",
    );
    register_hotkey(
        HOTKEY_SHIFT_FOCUS_RIGHT,
        RIGHT_KEY_CODE as u32,
        CARBON_HYPER_SHIFT_MASK,
        "Hyper-Shift-Right",
    );
    register_hotkey(
        HOTKEY_TOGGLE_GHOSTTY,
        RETURN_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-Enter",
    );
    register_hotkey(
        HOTKEY_RELOAD,
        R_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-R",
    );
    register_hotkey(
        HOTKEY_TOGGLE_FLOATING,
        F_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-F",
    );
    register_hotkey(
        HOTKEY_SPLIT_VERTICAL,
        V_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-V",
    );
    register_hotkey(
        HOTKEY_SPLIT_HORIZONTAL,
        H_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-H",
    );
    register_hotkey(
        HOTKEY_SPLIT_TOGGLE,
        T_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-T",
    );
    register_hotkey(
        HOTKEY_SPLIT_OFF,
        T_KEY_CODE as u32,
        CARBON_HYPER_SHIFT_MASK,
        "Hyper-Shift-T",
    );
    register_hotkey(
        HOTKEY_FLOATING_JOIN,
        G_KEY_CODE as u32,
        CARBON_HYPER_MASK,
        "Hyper-G",
    );
    register_hotkey(
        HOTKEY_FLOATING_LEAVE,
        G_KEY_CODE as u32,
        CARBON_HYPER_SHIFT_MASK,
        "Hyper-Shift-G",
    );
}

pub(crate) unsafe fn register_hotkey(id: u32, key_code: u32, modifiers: u32, label: &str) {
    let hotkey_id = EventHotKeyID {
        signature: HOTKEY_SIGNATURE,
        id,
    };
    let mut hotkey_ref: EventHotKeyRef = ptr::null_mut();
    let status = RegisterEventHotKey(
        key_code,
        modifiers,
        hotkey_id,
        GetApplicationEventTarget(),
        0,
        &mut hotkey_ref,
    );
    eprintln!("i3osx: registered {} status={}", label, status);
}

unsafe extern "C" fn carbon_hotkey_handler(
    _: EventHandlerCallRef,
    event: EventRef,
    _: *mut c_void,
) -> OSStatus {
    let mut hotkey_id = EventHotKeyID {
        signature: 0,
        id: 0,
    };
    let status = GetEventParameter(
        event,
        K_EVENT_PARAM_DIRECT_OBJECT,
        TYPE_EVENT_HOTKEY_ID,
        ptr::null_mut(),
        std::mem::size_of::<EventHotKeyID>() as u32,
        ptr::null_mut(),
        &mut hotkey_id as *mut _ as *mut c_void,
    );

    if status != 0 {
        return status;
    }

    match hotkey_id.id {
        HOTKEY_FLOATING_JOIN => {
            with_manager(|manager| manager.join_floating_group());
        }
        HOTKEY_FLOATING_LEAVE => {
            with_manager(|manager| manager.leave_floating_group());
        }
        HOTKEY_FOCUS_LEFT => {
            eprintln!("i3osx: focus-left hotkey pressed");
            with_manager(|manager| unsafe { manager.focus_left() });
        }
        HOTKEY_FOCUS_RIGHT => {
            eprintln!("i3osx: focus-right hotkey pressed");
            with_manager(|manager| unsafe { manager.focus_right() });
        }
        HOTKEY_SHIFT_FOCUS_LEFT => {
            eprintln!("i3osx: move-left hotkey pressed");
            with_manager(|manager| unsafe { manager.move_left() });
        }
        HOTKEY_SHIFT_FOCUS_RIGHT => {
            eprintln!("i3osx: move-right hotkey pressed");
            with_manager(|manager| unsafe { manager.move_right() });
        }
        HOTKEY_TOGGLE_GHOSTTY => {
            eprintln!("i3osx: Hyper-Enter pressed");
            with_manager(|manager| manager.execute_ghostty_toggle());
        }
        HOTKEY_TOGGLE_FLOATING => {
            eprintln!("i3osx: Hyper-F pressed");
            with_manager(|manager| unsafe { manager.toggle_floating() });
        }
        HOTKEY_SPLIT_VERTICAL => {
            eprintln!("i3osx: Hyper-V pressed");
            with_manager(|manager| unsafe { manager.set_split_mode(SplitOrientation::Vertical) });
        }
        HOTKEY_SPLIT_HORIZONTAL => {
            eprintln!("i3osx: Hyper-H pressed");
            with_manager(|manager| unsafe { manager.set_split_mode(SplitOrientation::Horizontal) });
        }
        HOTKEY_SPLIT_TOGGLE => {
            eprintln!("i3osx: Hyper-T pressed");
            with_manager(|manager| unsafe { manager.toggle_split_mode() });
        }
        HOTKEY_SPLIT_OFF => {
            eprintln!("i3osx: Hyper-Shift-T pressed");
            with_manager(|manager| unsafe { manager.turn_off_tab_mode() });
        }
        _ => {}
    }

    0
}

pub(crate) unsafe fn schedule_menu_bar_recheck() {
    thread_local! {
        static MENU_BAR_RECHECK_PENDING: Cell<bool> = const { Cell::new(false) };
    }

    if MENU_BAR_RECHECK_PENDING.with(|pending| {
        if pending.get() {
            true
        } else {
            pending.set(true);
            false
        }
    }) {
        return;
    }

    let block = ConcreteBlock::new(move |_: id| {
        MENU_BAR_RECHECK_PENDING.with(|pending| pending.set(false));
        let mut waiting_to_hide = false;
        with_manager(|manager| unsafe {
            if manager.menu_bar_state_changed() {
                manager.refresh();
            }
            waiting_to_hide = manager.menu_bar_waiting_to_hide();
        });
        if waiting_to_hide {
            unsafe { schedule_menu_bar_recheck() };
        }
    })
    .copy();

    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: 0.15_f64
        repeats: NO
        block: &*block
    ];
}

pub(crate) unsafe fn schedule_space_change_finish_after(
    delay: f64,
    generation: u64,
    wait_for_managed_destination: bool,
) {
    let block = ConcreteBlock::new(move |_: id| {
        with_manager(|manager| unsafe {
            if should_defer_space_change_fallback(
                wait_for_managed_destination,
                manager.pending_fullscreen_space_change_generation(),
                generation,
            ) {
                return;
            }
            manager.finish_active_space_change(generation);
        });
    })
    .copy();

    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: delay
        repeats: NO
        block: &*block
    ];
}

pub(crate) unsafe fn schedule_pending_fullscreen_space_change_recheck() {
    let mut generation = None;
    with_manager(|manager| {
        generation = manager.pending_fullscreen_space_change_generation();
    });
    let Some(generation) = generation else {
        return;
    };

    let already_scheduled = SPACE_CHANGE_RECHECK_GENERATION.with(|scheduled| {
        if scheduled.get() == Some(generation) {
            true
        } else {
            scheduled.set(Some(generation));
            false
        }
    });
    if !already_scheduled {
        schedule_fullscreen_space_change_recheck(generation, SPACE_CHANGE_EVENT_RECHECK_ATTEMPTS);
    }
}

unsafe fn schedule_fullscreen_space_change_recheck(generation: u64, attempts_remaining: u8) {
    let block = ConcreteBlock::new(move |_: id| {
        let mut still_pending = false;
        with_manager(|manager| unsafe {
            manager.finish_active_space_change_if_ready(generation);
            still_pending =
                manager.pending_fullscreen_space_change_generation() == Some(generation);
        });

        if should_continue_space_change_rechecks(still_pending, attempts_remaining) {
            unsafe {
                schedule_fullscreen_space_change_recheck(generation, attempts_remaining - 1);
            }
        } else {
            SPACE_CHANGE_RECHECK_GENERATION.with(|scheduled| {
                if scheduled.get() == Some(generation) {
                    scheduled.set(None);
                }
            });
        }
    })
    .copy();

    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: SPACE_CHANGE_EVENT_SETTLE_DELAY
        repeats: NO
        block: &*block
    ];
}

fn should_continue_space_change_rechecks(still_pending: bool, attempts_remaining: u8) -> bool {
    still_pending && attempts_remaining > 1
}

fn should_defer_space_change_fallback(
    wait_for_managed_destination: bool,
    pending_fullscreen_generation: Option<u64>,
    generation: u64,
) -> bool {
    wait_for_managed_destination && pending_fullscreen_generation == Some(generation)
}

unsafe fn start_split_resize_polling() {
    if SPLIT_RESIZE_POLL_TIMER.with(|timer| timer.get() != nil) {
        return;
    }
    let block = ConcreteBlock::new(|_: id| unsafe {
        let mut active = false;
        if let Some(cursor) = current_cursor_position_ax() {
            with_manager(|manager| active = manager.update_split_resize(cursor));
        } else {
            with_manager(|manager| active = manager.split_resize_active());
        }
        if !active {
            stop_split_resize_polling();
        }
    })
    .copy();
    let timer: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: SPLIT_RESIZE_POLL_INTERVAL
        repeats: YES
        block: &*block
    ];
    SPLIT_RESIZE_POLL_TIMER.with(|stored| stored.set(timer));
}

unsafe fn stop_split_resize_polling() {
    let timer = SPLIT_RESIZE_POLL_TIMER.with(|stored| stored.replace(nil));
    if timer != nil {
        let _: () = msg_send![timer, invalidate];
    }
}

unsafe fn start_external_drag_release_polling() {
    if EXTERNAL_DRAG_RELEASE_POLL_TIMER.with(|timer| timer.get() != nil) {
        return;
    }
    let block = ConcreteBlock::new(|_: id| unsafe {
        let pressed_buttons: usize = msg_send![class!(NSEvent), pressedMouseButtons];
        if pressed_buttons & 1 != 0 {
            return;
        }

        let mut release = None;
        let mut still_active = true;
        let manager_reached = with_manager(|manager| {
            release = manager.end_external_window_drag();
            still_active = manager.external_window_drag_active();
        });
        if manager_reached && !still_active {
            stop_external_drag_release_polling();
            if release == Some(true) {
                schedule_refresh_next_run_loop();
            } else if release == Some(false) {
                start_external_drag_settlement_polling();
            }
        }
    })
    .copy();
    let timer: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: EXTERNAL_DRAG_RELEASE_POLL_INTERVAL
        repeats: YES
        block: &*block
    ];
    EXTERNAL_DRAG_RELEASE_POLL_TIMER.with(|stored| stored.set(timer));
}

pub(crate) unsafe fn start_decoration_tracking() {
    if DECORATION_TRACKING_TIMER.with(|timer| timer.get() != nil) {
        return;
    }
    let block = ConcreteBlock::new(|_: id| unsafe {
        let buttons: usize = msg_send![class!(NSEvent), pressedMouseButtons];
        with_manager(|manager| {
            manager.track_decoration_frames();
            if buttons & 3 == 0 {
                manager.end_decoration_drag();
            }
        });
        if buttons & 3 == 0 {
            let timer = DECORATION_TRACKING_TIMER.with(|stored| stored.replace(nil));
            if timer != nil {
                let _: () = msg_send![timer, invalidate];
            }
            schedule_refresh_next_run_loop();
        }
    })
    .copy();
    let timer: id =
        msg_send![class!(NSTimer), timerWithTimeInterval: 1.0_f64/120.0 repeats: YES block:&*block];
    let run_loop: id = msg_send![class!(NSRunLoop), mainRunLoop];
    let mode = NSString::alloc(nil).init_str("kCFRunLoopCommonModes");
    let _: () = msg_send![run_loop, addTimer:timer forMode:mode];
    let _: () = msg_send![mode, release];
    DECORATION_TRACKING_TIMER.with(|stored| stored.set(timer));
}

unsafe fn stop_external_drag_release_polling() {
    let timer = EXTERNAL_DRAG_RELEASE_POLL_TIMER.with(|stored| stored.replace(nil));
    if timer != nil {
        let _: () = msg_send![timer, invalidate];
    }
}

unsafe fn start_external_drag_settlement_polling() {
    if EXTERNAL_DRAG_SETTLEMENT_POLL_TIMER.with(|timer| timer.get() != nil) {
        return;
    }
    EXTERNAL_DRAG_SETTLEMENT_ATTEMPTS_REMAINING
        .with(|attempts| attempts.set(EXTERNAL_DRAG_SETTLEMENT_POLL_ATTEMPTS));
    let block = ConcreteBlock::new(|_: id| unsafe {
        let mut settled = false;
        let mut pending = false;
        let manager_reached = with_manager(|manager| {
            settled = manager.finish_external_window_drag_settlement_if_geometry_changed();
            pending = manager.external_window_drag_settlement_pending();
        });
        if !manager_reached {
            return;
        }
        if settled {
            stop_external_drag_settlement_polling();
            schedule_refresh_next_run_loop();
            return;
        }
        if !pending {
            stop_external_drag_settlement_polling();
            return;
        }

        let attempts_remaining = EXTERNAL_DRAG_SETTLEMENT_ATTEMPTS_REMAINING.with(|attempts| {
            let remaining = attempts.get().saturating_sub(1);
            attempts.set(remaining);
            remaining
        });
        if attempts_remaining == 0 {
            with_manager(|manager| {
                manager.finish_external_window_drag_settlement();
            });
            stop_external_drag_settlement_polling();
            schedule_refresh_next_run_loop();
        }
    })
    .copy();
    let timer: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: EXTERNAL_DRAG_SETTLEMENT_POLL_INTERVAL
        repeats: YES
        block: &*block
    ];
    EXTERNAL_DRAG_SETTLEMENT_POLL_TIMER.with(|stored| stored.set(timer));
}

unsafe fn stop_external_drag_settlement_polling() {
    EXTERNAL_DRAG_SETTLEMENT_ATTEMPTS_REMAINING.with(|attempts| attempts.set(0));
    let timer = EXTERNAL_DRAG_SETTLEMENT_POLL_TIMER.with(|stored| stored.replace(nil));
    if timer != nil {
        let _: () = msg_send![timer, invalidate];
    }
}

unsafe fn start_screen_topology_settlement_polling() {
    SCREEN_TOPOLOGY_POLL_ATTEMPTS_REMAINING
        .with(|attempts| attempts.set(SCREEN_TOPOLOGY_POLL_ATTEMPTS));
    SCREEN_TOPOLOGY_STABLE_STREAK.with(|streak| streak.set(0));
    LAST_SCREEN_TOPOLOGY.with(|last| *last.borrow_mut() = None);
    if SCREEN_TOPOLOGY_POLL_TIMER.with(|timer| timer.get() != nil) {
        return;
    }

    let block = ConcreteBlock::new(|_: id| unsafe {
        let mut sample = None;
        let mut blocked = true;
        let manager_reached = with_manager(|manager| {
            if take_screen_parameters_change_pending() {
                manager.begin_screen_parameters_change();
            }
            blocked = manager.screen_topology_settlement_blocked();
            if !blocked {
                sample = Some(display_topology_fingerprint(&manager.windows));
            }
        });
        if !manager_reached {
            return;
        }

        let attempts_remaining = SCREEN_TOPOLOGY_POLL_ATTEMPTS_REMAINING.with(|attempts| {
            let remaining = attempts.get().saturating_sub(1);
            attempts.set(remaining);
            remaining
        });
        if blocked {
            if attempts_remaining == 0 {
                stop_screen_topology_settlement_polling();
                schedule_refresh_next_run_loop();
            }
            return;
        }

        let Some(sample) = sample else {
            return;
        };
        let all_windows_visible = sample.all_managed_windows_visible();
        let stable_streak = LAST_SCREEN_TOPOLOGY.with(|last| {
            let mut last = last.borrow_mut();
            let next = next_screen_topology_streak(
                last.as_ref(),
                &sample,
                SCREEN_TOPOLOGY_STABLE_STREAK.with(Cell::get),
            );
            *last = Some(sample);
            SCREEN_TOPOLOGY_STABLE_STREAK.with(|streak| streak.set(next));
            next
        });
        if (all_windows_visible && stable_streak >= SCREEN_TOPOLOGY_STABLE_SAMPLES)
            || attempts_remaining == 0
        {
            stop_screen_topology_settlement_polling();
            with_manager(|manager| manager.refresh());
        }
    })
    .copy();
    let timer: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: SCREEN_TOPOLOGY_POLL_INTERVAL
        repeats: YES
        block: &*block
    ];
    SCREEN_TOPOLOGY_POLL_TIMER.with(|stored| stored.set(timer));
}

unsafe fn stop_screen_topology_settlement_polling() {
    SCREEN_TOPOLOGY_POLL_ATTEMPTS_REMAINING.with(|attempts| attempts.set(0));
    SCREEN_TOPOLOGY_STABLE_STREAK.with(|streak| streak.set(0));
    LAST_SCREEN_TOPOLOGY.with(|last| *last.borrow_mut() = None);
    let timer = SCREEN_TOPOLOGY_POLL_TIMER.with(|stored| stored.replace(nil));
    if timer != nil {
        let _: () = msg_send![timer, invalidate];
    }
}

pub(crate) unsafe fn schedule_refresh_next_run_loop() {
    thread_local! {
        static REFRESH_PENDING: Cell<bool> = const { Cell::new(false) };
    }
    if REFRESH_PENDING.with(|pending| pending.replace(true)) {
        return;
    }
    let block = ConcreteBlock::new(|_: id| {
        REFRESH_PENDING.with(|pending| pending.set(false));
        with_manager(|manager| unsafe { manager.refresh() });
    })
    .copy();
    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: 0.0_f64
        repeats: NO
        block: &*block
    ];
}

unsafe fn schedule_focus_reconciliation() {
    LAST_FOCUS_EVENT.with(|last| last.set(Some(std::time::Instant::now())));
    if FOCUS_RECONCILE_TIMER.with(|timer| timer.get() != nil) {
        return;
    }
    let block = ConcreteBlock::new(|_: id| unsafe {
        if LAST_FOCUS_EVENT.with(|last| {
            last.get()
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(100))
        }) {
            return;
        }
        let timer = FOCUS_RECONCILE_TIMER.with(|timer| timer.replace(nil));
        if timer != nil {
            let _: () = msg_send![timer, invalidate];
        }
        schedule_refresh_next_run_loop();
    })
    .copy();
    let timer: id =
        msg_send![class!(NSTimer), timerWithTimeInterval: 0.025_f64 repeats: YES block: &*block];
    let run_loop: id = msg_send![class!(NSRunLoop), mainRunLoop];
    let mode = NSString::alloc(nil).init_str("kCFRunLoopCommonModes");
    let _: () = msg_send![run_loop, addTimer: timer forMode: mode];
    let _: () = msg_send![mode, release];
    FOCUS_RECONCILE_TIMER.with(|stored| stored.set(timer));
}

pub(crate) unsafe fn schedule_frame_verification_after(delay: f64) {
    // Coalesce on the earliest requested deadline: a pending far-out backoff retry must
    // not swallow the immediate verification a fresh enforcement pass just asked for.
    thread_local! {
        static NEXT_VERIFICATION_DEADLINE: Cell<f64> = const { Cell::new(f64::INFINITY) };
    }
    let delay = delay.max(0.0);
    let now: f64 = msg_send![class!(NSDate), timeIntervalSinceReferenceDate];
    let deadline = now + delay;
    let scheduled = NEXT_VERIFICATION_DEADLINE.with(|next| {
        if deadline < next.get() {
            next.set(deadline);
            true
        } else {
            false
        }
    });
    if !scheduled {
        return;
    }
    let block = ConcreteBlock::new(move |_: id| {
        NEXT_VERIFICATION_DEADLINE.with(|next| {
            if next.get() == deadline {
                next.set(f64::INFINITY);
            }
        });
        with_manager(|manager| unsafe { manager.verify_frame_transitions() });
    })
    .copy();
    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: delay
        repeats: NO
        block: &*block
    ];
}

unsafe fn schedule_launch_recheck(previous_window_count: usize) {
    let block = ConcreteBlock::new(move |_: id| {
        with_manager(|manager| unsafe {
            if manager.windows.len() == previous_window_count {
                manager.refresh();
            }
        });
    })
    .copy();
    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: 0.05_f64
        repeats: NO
        block: &*block
    ];
}

unsafe fn launched_manageable_application_pid(notification: id) -> Option<pid_t> {
    if notification == nil {
        return None;
    }
    let user_info: id = msg_send![notification, userInfo];
    if user_info == nil {
        return None;
    }
    let key = NSString::alloc(nil).init_str("NSWorkspaceApplicationKey");
    let app: id = msg_send![user_info, objectForKey: key];
    let _: () = msg_send![key, release];
    if app == nil {
        return None;
    }
    Some(msg_send![app, processIdentifier])
}

unsafe fn schedule_app_observer_attach(pid: pid_t, attempt: usize) {
    let Some(&delay) = APP_OBSERVER_ATTACH_DELAYS.get(attempt) else {
        return;
    };
    let block = ConcreteBlock::new(move |_: id| unsafe {
        let mut attached = false;
        with_manager(|manager| attached = manager.ensure_app_observer(pid));
        if attached {
            // The first window may have appeared before the observer attached; reconcile
            // now instead of waiting for its AXWindowCreated notification that never comes.
            schedule_refresh_next_run_loop();
        } else {
            schedule_app_observer_attach(pid, attempt + 1);
        }
    })
    .copy();
    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: delay
        repeats: NO
        block: &*block
    ];
}

pub(crate) unsafe fn install_refresh_monitors() {
    crate::window_events::observe_session();
    crate::mission_control::install();
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let workspace_center: id = msg_send![workspace, notificationCenter];
    let refresh_block = ConcreteBlock::new(|_: id| unsafe {
        schedule_refresh_next_run_loop();
    })
    .copy();

    for notification in ["NSWorkspaceDidWakeNotification"] {
        let name = NSString::alloc(nil).init_str(notification);
        let _: id = msg_send![
            workspace_center,
            addObserverForName: name
            object: nil
            queue: nil
            usingBlock: &*refresh_block
        ];
        let _: () = msg_send![name, release];
    }

    for (notification, activated) in [
        ("NSWorkspaceDidDeactivateApplicationNotification", false),
        ("NSWorkspaceDidActivateApplicationNotification", true),
    ] {
        let focus_block = ConcreteBlock::new(move |_: id| unsafe {
            with_manager(|manager| {
                manager.application_focus_changed();
                if activated && let Some(pid) = frontmost_application_pid() {
                    let app = AXUIElementCreateApplication(pid);
                    if !app.is_null() {
                        manager.handle_focus_changed(app);
                        CFRelease(app as CFTypeRef);
                    }
                }
            });
            schedule_focus_reconciliation();
        })
        .copy();
        let name = NSString::alloc(nil).init_str(notification);
        let _: id = msg_send![workspace_center, addObserverForName: name object: nil queue: nil usingBlock: &*focus_block];
        let _: () = msg_send![name, release];
        Box::leak(Box::new(focus_block));
    }

    let launch_name = NSString::alloc(nil).init_str("NSWorkspaceDidLaunchApplicationNotification");
    let launch_block = ConcreteBlock::new(|notification: id| unsafe {
        let pid = launched_manageable_application_pid(notification);
        let mut previous_window_count = 0;
        let mut observer_attached = false;
        with_manager(|manager| {
            previous_window_count = manager.windows.len();
            if let Some(pid) = pid {
                observer_attached = manager.ensure_app_observer(pid);
            }
        });
        schedule_refresh_next_run_loop();
        schedule_launch_recheck(previous_window_count);
        if let Some(pid) = pid
            && !observer_attached
        {
            schedule_app_observer_attach(pid, 0);
        }
    })
    .copy();
    let _: id = msg_send![
        workspace_center,
        addObserverForName: launch_name
        object: nil
        queue: nil
        usingBlock: &*launch_block
    ];
    let _: () = msg_send![launch_name, release];
    Box::leak(Box::new(launch_block));

    let space_name = NSString::alloc(nil).init_str("NSWorkspaceActiveSpaceDidChangeNotification");
    let space_block = ConcreteBlock::new(|_: id| unsafe {
        let mut generation = 0;
        with_manager(|manager| generation = manager.active_space_changed());
        if generation != 0 {
            schedule_pending_fullscreen_space_change_recheck();
            schedule_space_change_finish_after(SPACE_CHANGE_FALLBACK_DELAYS[0], generation, true);
            schedule_space_change_finish_after(SPACE_CHANGE_FALLBACK_DELAYS[1], generation, false);
        }
    })
    .copy();
    let _: id = msg_send![
        workspace_center,
        addObserverForName: space_name
        object: nil
        queue: nil
        usingBlock: &*space_block
    ];
    let _: () = msg_send![space_name, release];
    Box::leak(Box::new(space_block));

    let app_center: id = msg_send![class!(NSNotificationCenter), defaultCenter];
    let screen_name =
        NSString::alloc(nil).init_str("NSApplicationDidChangeScreenParametersNotification");
    let screen_block = ConcreteBlock::new(|_: id| {
        mark_screen_parameters_changed();
        start_screen_topology_settlement_polling();
    })
    .copy();
    let _: id = msg_send![
        app_center,
        addObserverForName: screen_name
        object: nil
        queue: nil
        usingBlock: &*screen_block
    ];
    let _: () = msg_send![screen_name, release];
    Box::leak(Box::new(screen_block));
    Box::leak(Box::new(refresh_block));

    let termination_name =
        NSString::alloc(nil).init_str("NSWorkspaceDidTerminateApplicationNotification");
    let termination_block = ConcreteBlock::new(|_: id| unsafe {
        with_manager(|manager| manager.remove_ax_observers_for_terminated_apps());
        schedule_refresh_next_run_loop();
    })
    .copy();
    let _: id = msg_send![
        workspace_center,
        addObserverForName: termination_name
        object: nil
        queue: nil
        usingBlock: &*termination_block
    ];
    let _: () = msg_send![termination_name, release];
    Box::leak(Box::new(termination_block));

    let event_mask = NS_EVENT_MASK_LEFT_MOUSE_DOWN
        | NS_EVENT_MASK_LEFT_MOUSE_UP
        | NS_EVENT_MASK_LEFT_MOUSE_DRAGGED
        | NS_EVENT_MASK_RIGHT_MOUSE_DOWN
        | NS_EVENT_MASK_RIGHT_MOUSE_UP
        | NS_EVENT_MASK_MOUSE_MOVED;
    let event_block = ConcreteBlock::new(|event: id| unsafe {
        let event_type: u64 = msg_send![event, type];
        match event_type {
            NS_EVENT_TYPE_LEFT_MOUSE_DOWN => {
                let mut captured = false;
                if let Some(cursor) = event_cursor_position_ax(event) {
                    let target = mouse_event_target(event);
                    with_manager(|manager| {
                        let owner = manager.begin_decoration_interaction(cursor, target);
                        if !crate::mission_control::active() {
                            captured = manager.begin_split_resize(cursor, owner);
                        }
                    });
                }
                if captured {
                    start_split_resize_polling();
                }
            }
            NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED => {
                start_decoration_tracking();
                let cursor = event_cursor_position_ax(event);
                let mut external_drag_active = false;
                with_manager(|manager| {
                    if manager.split_resize_active() {
                        if let Some(cursor) = cursor {
                            manager.update_split_resize(cursor);
                        }
                    } else {
                        manager.begin_external_window_drag();
                        external_drag_active = manager.external_window_drag_active();
                    }
                });
                if external_drag_active {
                    start_external_drag_release_polling();
                }
            }
            NS_EVENT_TYPE_LEFT_MOUSE_UP => {
                crate::companion_motion::release_interaction();
                stop_split_resize_polling();
                let mut external_drag_release = None;
                let mut split_resize_ended = false;
                if let Some(cursor) = event_cursor_position_ax(event) {
                    with_manager(|manager| {
                        external_drag_release = manager.end_external_window_drag();
                        split_resize_ended = manager.end_split_resize(cursor);
                    });
                } else {
                    with_manager(|manager| {
                        external_drag_release = manager.end_external_window_drag();
                        split_resize_ended = manager.cancel_split_resize();
                    });
                }
                if external_drag_release.is_some() {
                    stop_external_drag_release_polling();
                }
                if external_drag_release == Some(true) || split_resize_ended {
                    schedule_refresh_next_run_loop();
                } else if external_drag_release == Some(false) {
                    start_external_drag_settlement_polling();
                }
                // Finish presentation-focus handoff from a fresh native read,
                // including clicks which never became a managed drag.
                schedule_refresh_next_run_loop();
            }
            NS_EVENT_TYPE_MOUSE_MOVED => schedule_menu_bar_recheck(),
            NS_EVENT_TYPE_RIGHT_MOUSE_UP => {
                crate::companion_motion::release_interaction();
                schedule_refresh_next_run_loop();
            }
            NS_EVENT_TYPE_RIGHT_MOUSE_DOWN => {
                if let Some(cursor) = event_cursor_position_ax(event) {
                    let target = mouse_event_target(event);
                    with_manager(|manager| {
                        manager.begin_decoration_interaction(cursor, target);
                    });
                }
                schedule_refresh_next_run_loop();
            }
            _ => schedule_refresh_next_run_loop(),
        }
    })
    .copy();
    let _: id = msg_send![
        class!(NSEvent),
        addGlobalMonitorForEventsMatchingMask: event_mask
        handler: &*event_block
    ];
    Box::leak(Box::new(event_block));
}

pub(crate) unsafe fn install_safety_refresh_timer() {
    let mission_control = ConcreteBlock::new(|_: id| unsafe {
        crate::mission_control::poll();
    })
    .copy();
    let timer: id = msg_send![class!(NSTimer), timerWithTimeInterval: 0.1_f64 repeats: YES block: &*mission_control];
    let run_loop: id = msg_send![class!(NSRunLoop), mainRunLoop];
    let _: () =
        msg_send![run_loop, addTimer: timer forMode: ax_string("kCFRunLoopCommonModes") as id];
    Box::leak(Box::new(mission_control));
    // The launchd/just stop path uses SIGTERM. Restore preferences on main rather
    // than doing Foundation, IO, or locks inside an asynchronous signal handler.
    libc::signal(
        libc::SIGTERM,
        request_termination as *const () as libc::sighandler_t,
    );
    libc::signal(
        libc::SIGINT,
        request_termination as *const () as libc::sighandler_t,
    );
    let decorations = ConcreteBlock::new(|_: id| {
        if TERMINATE_REQUESTED.load(Ordering::Relaxed) {
            with_manager(|manager| unsafe {
                manager.stop_management();
            });
            unsafe {
                let app = NSApplication::sharedApplication(nil);
                let _: () = msg_send![app, terminate: nil];
            }
            return;
        }
        with_manager(|manager| unsafe {
            manager.poll_decorations();
        });
    })
    .copy();
    let timer: id = msg_send![class!(NSTimer), timerWithTimeInterval: 0.5_f64 repeats: YES block: &*decorations];
    let run_loop: id = msg_send![class!(NSRunLoop), mainRunLoop];
    let mode = NSString::alloc(nil).init_str("kCFRunLoopCommonModes");
    let _: () = msg_send![run_loop, addTimer: timer forMode: mode];
    let _: () = msg_send![mode, release];
    Box::leak(Box::new(decorations));

    let cleanup = ConcreteBlock::new(|_: id| {
        with_manager(|manager| unsafe {
            manager.stop_management();
        });
    })
    .copy();
    let center: id = msg_send![class!(NSNotificationCenter), defaultCenter];
    let name = NSString::alloc(nil).init_str("NSApplicationWillTerminateNotification");
    let _: id =
        msg_send![center, addObserverForName: name object: nil queue: nil usingBlock: &*cleanup];
    let _: () = msg_send![name, release];
    Box::leak(Box::new(cleanup));
    let block = ConcreteBlock::new(|_: id| {
        with_manager(|manager| unsafe {
            manager.remove_ax_observers_for_terminated_apps();
            manager.refresh();
        });
    })
    .copy();

    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: 30.0_f64
        repeats: YES
        block: &*block
    ];
    Box::leak(Box::new(block));
}

#[cfg(test)]
mod space_change_event_tests {
    use super::*;

    #[test]
    fn screen_parameter_changes_remain_pending_until_consumed() {
        let _ = take_screen_parameters_change_pending();
        mark_screen_parameters_changed();
        mark_screen_parameters_changed();

        assert!(take_screen_parameters_change_pending());
        assert!(!take_screen_parameters_change_pending());
    }

    #[test]
    fn topology_settlement_requires_consecutive_equivalent_samples() {
        let sample = DisplayTopologyFingerprint::default();
        let changed = DisplayTopologyFingerprint {
            screens: vec![(1, [0; 4], [0; 4])],
            ..DisplayTopologyFingerprint::default()
        };

        assert_eq!(next_screen_topology_streak(None, &sample, 0), 1);
        assert_eq!(next_screen_topology_streak(Some(&sample), &sample, 1), 2);
        assert_eq!(next_screen_topology_streak(Some(&sample), &changed, 2), 1);
    }

    #[test]
    fn focus_events_trigger_fast_space_change_rechecks() {
        assert!(is_space_change_focus_notification("AXFocusedWindowChanged"));
        assert!(is_space_change_focus_notification("AXMainWindowChanged"));
        assert!(!is_space_change_focus_notification("AXWindowMoved"));
        assert!(!is_space_change_focus_notification("AXWindowResized"));
    }

    #[test]
    fn event_rechecks_cover_the_gap_between_fallback_timers() {
        let recheck_window =
            SPACE_CHANGE_EVENT_SETTLE_DELAY * f64::from(SPACE_CHANGE_EVENT_RECHECK_ATTEMPTS);

        assert!(recheck_window > SPACE_CHANGE_FALLBACK_DELAYS[0]);
        assert!(recheck_window < SPACE_CHANGE_FALLBACK_DELAYS[1]);
    }

    #[test]
    fn event_rechecks_stop_after_success_or_attempt_limit() {
        assert!(should_continue_space_change_rechecks(true, 2));
        assert!(!should_continue_space_change_rechecks(false, 2));
        assert!(!should_continue_space_change_rechecks(true, 1));
    }

    #[test]
    fn first_fallback_does_not_despawn_a_pending_fullscreen_return() {
        assert!(should_defer_space_change_fallback(true, Some(7), 7));
        assert!(!should_defer_space_change_fallback(true, Some(6), 7));
        assert!(!should_defer_space_change_fallback(false, Some(7), 7));
    }
}
