#[cfg(test)]
use crate::config::WindowRule;
use crate::config::{AppConfig, PersistentWindowKey, RuleAction};
use crate::model::{
    CGPoint, CGSize, ChromeIdentity, Frame, ManagedWindow, ScreenInfo, normalize_window_title,
};
use cocoa::base::{BOOL, YES, id, nil};
use cocoa::foundation::{NSAutoreleasePool, NSPoint, NSRect, NSSize, NSString};
use core_foundation::base::{CFRelease, CFRetain, CFTypeRef};
use core_foundation::string::CFStringRef;
use libc::{c_char, c_int, c_long, c_uint, c_void, pid_t};
use objc::{class, msg_send, sel, sel_impl};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};

use std::ptr;

pub(crate) unsafe fn event_cursor_position_ax(event: id) -> Option<(f64, f64)> {
    if event == nil {
        return None;
    }
    let cg_event: CGEventRef = msg_send![event, CGEvent];
    if cg_event.is_null() {
        return None;
    }
    let point = CGEventGetLocation(cg_event);
    Some((point.x, point.y))
}

pub(crate) unsafe fn current_cursor_position_ax() -> Option<(f64, f64)> {
    let event = CGEventCreate(ptr::null());
    if event.is_null() {
        return None;
    }
    let point = CGEventGetLocation(event);
    CFRelease(event as CFTypeRef);
    Some((point.x, point.y))
}

pub(crate) const TAB_HEIGHT: f64 = 22.0;
pub(crate) const MENU_BAR_REVEAL_STRIP: f64 = 3.0;

pub(crate) struct AutoreleasePoolGuard(id);

// AX exposes window position and size as separate writes. This short-lived
// WindowServer transaction prevents their intermediate geometry from being presented.
pub(crate) struct WindowServerUpdateGuard {
    connection: c_int,
    active: bool,
}

thread_local! {
    static MANAGED_AX_GEOMETRY_WRITE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub(crate) struct ManagedAxGeometryWriteGuard;

impl ManagedAxGeometryWriteGuard {
    pub(crate) fn new() -> Self {
        MANAGED_AX_GEOMETRY_WRITE_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for ManagedAxGeometryWriteGuard {
    fn drop(&mut self) {
        MANAGED_AX_GEOMETRY_WRITE_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

pub(crate) fn managed_ax_geometry_write_active() -> bool {
    MANAGED_AX_GEOMETRY_WRITE_DEPTH.with(|depth| depth.get() != 0)
}

impl WindowServerUpdateGuard {
    pub(crate) unsafe fn new() -> Self {
        let connection = SLSMainConnectionID();
        Self {
            connection,
            active: connection != 0 && SLSDisableUpdate(connection) == 0,
        }
    }
}

impl Drop for WindowServerUpdateGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                let _ = SLSReenableUpdate(self.connection);
            }
        }
    }
}

impl AutoreleasePoolGuard {
    pub(crate) unsafe fn new() -> Self {
        Self(NSAutoreleasePool::new(nil))
    }
}

impl Drop for AutoreleasePoolGuard {
    fn drop(&mut self) {
        unsafe {
            self.0.drain();
        }
    }
}
pub(crate) const NS_WINDOW_STYLE_MASK_BORDERLESS: u64 = 0;
pub(crate) const NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL: u64 = 1 << 7;
pub(crate) const NS_BACKING_STORE_BUFFERED: u64 = 2;
// Owner-relative decorations; top tabs stay below system presentation.
// Keep the status bar at its previously deployed level, per user preference.
pub(crate) const NS_DECORATION_WINDOW_LEVEL: i64 = 0;
pub(crate) const NS_I3_TAB_WINDOW_LEVEL: i64 = 4;
pub(crate) const NS_I3_GUARD_WINDOW_LEVEL: i64 = 5;
pub(crate) const NS_I3_STATUS_WINDOW_LEVEL: i64 = 502;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: u64 = 1 << 0;
#[cfg(test)]
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE: u64 = 1 << 1;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT: u64 = 1 << 3;
#[cfg(test)]
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: u64 = 1 << 4;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: u64 = 1 << 6;
#[cfg(test)]
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: u64 = 1 << 8;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE: u64 = 1 << 9;
pub(crate) const NS_EVENT_MASK_LEFT_MOUSE_DOWN: u64 = 1 << 1;
pub(crate) const NS_EVENT_MASK_LEFT_MOUSE_UP: u64 = 1 << 2;
pub(crate) const NS_EVENT_MASK_RIGHT_MOUSE_DOWN: u64 = 1 << 3;
pub(crate) const NS_EVENT_MASK_RIGHT_MOUSE_UP: u64 = 1 << 4;
pub(crate) const NS_EVENT_MASK_MOUSE_MOVED: u64 = 1 << 5;
pub(crate) const NS_EVENT_MASK_LEFT_MOUSE_DRAGGED: u64 = 1 << 6;
pub(crate) const NS_EVENT_TYPE_LEFT_MOUSE_DOWN: u64 = 1;
pub(crate) const NS_EVENT_TYPE_RIGHT_MOUSE_DOWN: u64 = 3;
pub(crate) const NS_EVENT_TYPE_RIGHT_MOUSE_UP: u64 = 4;
pub(crate) const NS_EVENT_TYPE_LEFT_MOUSE_UP: u64 = 2;
pub(crate) const NS_EVENT_TYPE_MOUSE_MOVED: u64 = 5;
pub(crate) const NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED: u64 = 6;

pub(crate) const K_AX_VALUE_CGPOINT_TYPE: AXValueType = 1;
pub(crate) const K_AX_VALUE_CGSIZE_TYPE: AXValueType = 2;

pub(crate) unsafe fn ax_elements_equal(left: AXUIElementRef, right: AXUIElementRef) -> bool {
    left == right
        || (!left.is_null()
            && !right.is_null()
            && CFEqual(left as CFTypeRef, right as CFTypeRef) != 0)
}

pub(crate) unsafe fn native_window_id(element: AXUIElementRef) -> Option<u32> {
    let mut window_id = 0_u32;
    (_AXUIElementGetWindow(element, &mut window_id) == 0 && window_id != 0).then_some(window_id)
}

pub(crate) fn chrome_panel_collection_behavior() -> u64 {
    NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
        | NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT
        | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
        | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE
}

pub(crate) fn tab_panel_collection_behavior() -> u64 {
    NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT
        | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
        | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE
}

#[cfg(test)]
mod overlay_collection_behavior_tests {
    use super::*;

    #[test]
    fn spacebar_is_replicated_without_joining_fullscreen_spaces() {
        let behavior = chrome_panel_collection_behavior();

        assert_ne!(
            behavior & NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES,
            0
        );
        assert_eq!(
            behavior & NS_WINDOW_COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE,
            0
        );
        assert_ne!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT, 0);
        assert_ne!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE, 0);
        assert_eq!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY, 0);
        assert_ne!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE, 0);
        assert_eq!(
            behavior & NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY,
            0,
            "chrome panels must not join fullscreen app Spaces"
        );
        assert_eq!(
            behavior,
            NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
                | NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT
                | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
                | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE
        );
    }

    #[test]
    fn tab_bar_stays_local_to_its_native_space() {
        let behavior = tab_panel_collection_behavior();

        assert_eq!(
            behavior & NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES,
            0
        );
        assert_eq!(
            behavior & NS_WINDOW_COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE,
            0
        );
        assert_ne!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT, 0);
        assert_ne!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE, 0);
        assert_ne!(behavior & NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE, 0);
    }
}

pub(crate) unsafe fn active_menu_bar_frame_for_screen(screen: ScreenInfo) -> Option<Frame> {
    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    let list = CGWindowListCopyWindowInfo(
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
        0,
    );
    if list.is_null() {
        return None;
    }

    let count = CFArrayGetCount(list as CFArrayRef);
    let mut detected = None;

    for index in 0..count {
        let dict = CFArrayGetValueAtIndex(list as CFArrayRef, index) as id;
        if dict == nil {
            continue;
        }

        let owner = nsdict_string(dict, "kCGWindowOwnerName").unwrap_or_default();
        if owner != "SystemUIServer" {
            continue;
        }

        let layer = nsdict_i64(dict, "kCGWindowLayer").unwrap_or_default();
        if !(20..=30).contains(&layer) {
            continue;
        }

        let Some(frame) = nsdict_bounds(dict, "kCGWindowBounds") else {
            continue;
        };

        let near_screen_top = (frame.y - screen.physical_frame.y).abs() <= 4.0;
        let menu_like_height = (16.0..=44.0).contains(&frame.height);
        let meaningful_overlap = horizontal_overlap(frame, screen.physical_frame)
            >= screen.physical_frame.width.min(frame.width) * 0.45;

        if near_screen_top && menu_like_height && meaningful_overlap {
            detected = Some(frame);
            break;
        }
    }

    CFRelease(list as CFTypeRef);
    detected
}

pub(crate) unsafe fn nsdict_string(dict: id, key: &str) -> Option<String> {
    let key = NSString::alloc(nil).init_str(key);
    let value: id = msg_send![dict, objectForKey: key];
    let result = nsstring_to_string(value);
    let _: () = msg_send![key, release];
    result
}

pub(crate) unsafe fn nsdict_i64(dict: id, key: &str) -> Option<i64> {
    let key = NSString::alloc(nil).init_str(key);
    let value: id = msg_send![dict, objectForKey: key];
    let _: () = msg_send![key, release];
    if value == nil {
        return None;
    }
    Some(msg_send![value, longLongValue])
}

pub(crate) unsafe fn nsdict_f64(dict: id, key: &str) -> Option<f64> {
    let key = NSString::alloc(nil).init_str(key);
    let value: id = msg_send![dict, objectForKey: key];
    let _: () = msg_send![key, release];
    if value == nil {
        return None;
    }
    Some(msg_send![value, doubleValue])
}

pub(crate) unsafe fn nsdict_bounds(dict: id, key: &str) -> Option<Frame> {
    let key = NSString::alloc(nil).init_str(key);
    let bounds: id = msg_send![dict, objectForKey: key];
    let _: () = msg_send![key, release];
    if bounds == nil {
        return None;
    }

    Some(Frame {
        x: nsdict_f64(bounds, "X")?,
        y: nsdict_f64(bounds, "Y")?,
        width: nsdict_f64(bounds, "Width")?,
        height: nsdict_f64(bounds, "Height")?,
    })
}

pub(crate) fn horizontal_overlap(a: Frame, b: Frame) -> f64 {
    let left = a.x.max(b.x);
    let right = (a.x + a.width).min(b.x + b.width);
    (right - left).max(0.0)
}

pub(crate) unsafe fn mouse_in_reveal_strip(tab_frame: NSRect) -> bool {
    let mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
    mouse.x >= tab_frame.origin.x
        && mouse.x <= tab_frame.origin.x + tab_frame.size.width
        && mouse.y >= tab_frame.origin.y + tab_frame.size.height - MENU_BAR_REVEAL_STRIP
        && mouse.y <= tab_frame.origin.y + tab_frame.size.height + 1.0
}

pub(crate) unsafe fn overlay_frame_for(cg_frame: Frame, height: f64) -> NSRect {
    ns_rect_from_ax_frame(Frame {
        x: cg_frame.x,
        y: cg_frame.y,
        width: cg_frame.width,
        height,
    })
}

pub(crate) unsafe fn ns_rect_from_ax_frame(frame: Frame) -> NSRect {
    let screen_height = main_screen_height();
    let y = screen_height - frame.y - frame.height;
    NSRect::new(
        NSPoint::new(frame.x, y),
        NSSize::new(frame.width.max(1.0), frame.height.max(1.0)),
    )
}

pub(crate) unsafe fn screen_infos() -> Vec<ScreenInfo> {
    let screens: id = msg_send![class!(NSScreen), screens];
    let count: usize = msg_send![screens, count];
    let screen_height = main_screen_height();
    let mut result = Vec::new();

    for index in 0..count {
        let screen: id = msg_send![screens, objectAtIndex: index];
        let screen_frame: NSRect = msg_send![screen, frame];
        let visible_frame: NSRect = msg_send![screen, visibleFrame];
        let description: id = msg_send![screen, deviceDescription];
        let screen_number_key = NSString::alloc(nil).init_str("NSScreenNumber");
        let screen_number: id = msg_send![description, objectForKey: screen_number_key];
        let display_id = if screen_number == nil {
            0
        } else {
            msg_send![screen_number, unsignedIntValue]
        };
        let _: () = msg_send![screen_number_key, release];
        let physical_top_ax_y = screen_height - (screen_frame.origin.y + screen_frame.size.height);
        let visible_top_ax_y = screen_height - (visible_frame.origin.y + visible_frame.size.height);

        result.push(ScreenInfo {
            display_id,
            frame: Frame {
                x: visible_frame.origin.x,
                y: visible_top_ax_y.max(0.0),
                width: visible_frame.size.width,
                height: visible_frame.size.height,
            },
            physical_frame: Frame {
                x: screen_frame.origin.x,
                y: physical_top_ax_y.max(0.0),
                width: screen_frame.size.width,
                height: screen_frame.size.height,
            },
        });
    }

    if result.is_empty() {
        let frame = Frame {
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 800.0,
        };
        result.push(ScreenInfo {
            display_id: 0,
            frame,
            physical_frame: frame,
        });
    }

    result
}

pub(crate) unsafe fn current_space_id(display_id: u32) -> Option<u64> {
    let uuid = CGDisplayCreateUUIDFromDisplayID(display_id);
    if uuid.is_null() {
        return None;
    }
    let uuid_string = CFUUIDCreateString(ptr::null(), uuid);
    let space_id = if uuid_string.is_null() {
        0
    } else {
        SLSManagedDisplayGetCurrentSpace(SLSMainConnectionID(), uuid_string)
    };
    if !uuid_string.is_null() {
        CFRelease(uuid_string as CFTypeRef);
    }
    CFRelease(uuid);
    (space_id != 0).then_some(space_id)
}

pub(crate) unsafe fn display_space_indices(display_id: u32) -> Vec<(usize, bool)> {
    let Some(current_space_id) = current_space_id(display_id) else {
        return Vec::new();
    };
    let managed_displays = SLSCopyManagedDisplaySpaces(SLSMainConnectionID());
    let spaces_key = NSString::alloc(nil).init_str("Spaces");
    let mut result = Vec::new();
    let mut global_index = 1_usize;

    if !managed_displays.is_null() {
        let display_count = CFArrayGetCount(managed_displays);
        for display_index in 0..display_count {
            let display = CFArrayGetValueAtIndex(managed_displays, display_index) as id;
            let spaces: id = msg_send![display, objectForKey: spaces_key];
            if spaces == nil {
                continue;
            }
            let count: usize = msg_send![spaces, count];
            let mut display_entries = Vec::new();
            let mut contains_current = false;
            for index in 0..count {
                let space: id = msg_send![spaces, objectAtIndex: index];
                let sid = nsdict_i64(space, "id64").unwrap_or_default() as u64;
                contains_current |= sid == current_space_id;
                display_entries.push((global_index, sid == current_space_id));
                global_index += 1;
            }
            if contains_current {
                result = display_entries;
                break;
            }
        }
        CFRelease(managed_displays as CFTypeRef);
    }
    let _: () = msg_send![spaces_key, release];
    result
}

pub(crate) fn build_screen_groups(
    screens: &[ScreenInfo],
    windows: &[ManagedWindow],
) -> Vec<Vec<usize>> {
    let mut groups = vec![Vec::new(); screens.len().max(1)];

    for (index, window) in windows.iter().enumerate() {
        let screen_index = screen_index_for_frame(screens, window.frame).unwrap_or(0);
        groups[screen_index].push(index);
    }

    groups
}

pub(crate) fn screen_index_for_frame(screens: &[ScreenInfo], frame: Frame) -> Option<usize> {
    screens
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            intersection_area(a.frame, frame).total_cmp(&intersection_area(b.frame, frame))
        })
        .map(|(index, _)| index)
}

pub(crate) fn reasonable_floating_frame(current: Frame) -> Frame {
    let screens = unsafe { screen_infos() };
    let screen = screen_index_for_frame(&screens, current)
        .and_then(|index| screens.get(index).copied())
        .map(|screen| screen.frame)
        .unwrap_or(Frame {
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 800.0,
        });

    let width = (screen.width * 0.46)
        .clamp(640.0, 1180.0)
        .min(screen.width * 0.92);
    let height = (screen.height * 0.50)
        .clamp(420.0, 860.0)
        .min(screen.height * 0.86);

    Frame {
        x: screen.x + ((screen.width - width) / 2.0).max(0.0),
        y: screen.y + ((screen.height - height) / 2.0).max(0.0),
        width,
        height,
    }
}

pub(crate) fn intersection_area(a: Frame, b: Frame) -> f64 {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    let width = (right - left).max(0.0);
    let height = (bottom - top).max(0.0);
    width * height
}

fn position_needs_update(current: Frame, target: Frame) -> bool {
    !current.x.is_finite()
        || !current.y.is_finite()
        || (current.x - target.x)
            .abs()
            .max((current.y - target.y).abs())
            > 0.5
}

fn size_needs_update(current: Frame, target: Frame) -> bool {
    !current.width.is_finite()
        || !current.height.is_finite()
        || (current.width - target.width)
            .abs()
            .max((current.height - target.height).abs())
            > 0.5
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameUpdateOrder {
    PositionThenSize,
    SizeThenPosition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ManagedFrameUpdatePlan {
    None,
    Position,
    Size,
    PositionSizePosition,
    SizePositionSize,
}

fn frame_update_order(current: Frame, target: Frame) -> FrameUpdateOrder {
    const TOLERANCE: f64 = 0.5;
    if !current.width.is_finite()
        || !current.height.is_finite()
        || target.width < current.width - TOLERANCE
        || target.height < current.height - TOLERANCE
    {
        FrameUpdateOrder::SizeThenPosition
    } else {
        FrameUpdateOrder::PositionThenSize
    }
}

fn managed_frame_update_plan(current: Frame, target: Frame) -> ManagedFrameUpdatePlan {
    match (
        position_needs_update(current, target),
        size_needs_update(current, target),
        frame_update_order(current, target),
    ) {
        (false, false, _) => ManagedFrameUpdatePlan::None,
        (true, false, _) => ManagedFrameUpdatePlan::Position,
        (false, true, _) => ManagedFrameUpdatePlan::Size,
        (true, true, FrameUpdateOrder::SizeThenPosition) => {
            ManagedFrameUpdatePlan::SizePositionSize
        }
        (true, true, FrameUpdateOrder::PositionThenSize) => {
            ManagedFrameUpdatePlan::PositionSizePosition
        }
    }
}

pub(crate) fn frame_needs_update(current: Frame, target: Frame) -> bool {
    position_needs_update(current, target) || size_needs_update(current, target)
}

#[cfg(test)]
mod frame_update_tests {
    use super::*;

    #[test]
    fn managed_geometry_write_guard_tracks_nested_writes() {
        assert!(!managed_ax_geometry_write_active());
        let outer = ManagedAxGeometryWriteGuard::new();
        assert!(managed_ax_geometry_write_active());
        {
            let _inner = ManagedAxGeometryWriteGuard::new();
            assert!(managed_ax_geometry_write_active());
        }
        assert!(managed_ax_geometry_write_active());
        drop(outer);
        assert!(!managed_ax_geometry_write_active());
    }

    #[test]
    pub(crate) fn ignores_subpixel_frame_differences() {
        let current = Frame {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
        };
        let target = Frame {
            x: 10.2,
            y: 20.2,
            width: 800.2,
            height: 600.2,
        };

        assert!(!frame_needs_update(current, target));
    }

    #[test]
    fn ignores_accumulated_subpixel_differences_per_component() {
        let current = Frame {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
        };
        let target = Frame {
            x: 10.4,
            y: 20.4,
            width: 800.4,
            height: 600.4,
        };

        assert!(!frame_needs_update(current, target));
    }

    #[test]
    pub(crate) fn applies_meaningful_frame_differences() {
        let current = Frame {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
        };
        let target = Frame {
            width: 780.0,
            ..current
        };

        assert!(frame_needs_update(current, target));
    }

    #[test]
    fn shrinking_precedes_moving_to_avoid_native_position_clamping() {
        let full_screen = Frame {
            x: 0.0,
            y: 44.0,
            width: 1440.0,
            height: 856.0,
        };
        let right_split = Frame {
            x: 720.0,
            width: 720.0,
            ..full_screen
        };

        assert_eq!(
            frame_update_order(full_screen, right_split),
            FrameUpdateOrder::SizeThenPosition
        );
        assert_eq!(
            managed_frame_update_plan(full_screen, right_split),
            ManagedFrameUpdatePlan::SizePositionSize
        );
    }

    #[test]
    fn moving_precedes_growing_to_avoid_native_size_clamping() {
        let full_screen = Frame {
            x: 0.0,
            y: 44.0,
            width: 1440.0,
            height: 856.0,
        };
        let right_split = Frame {
            x: 720.0,
            width: 720.0,
            ..full_screen
        };

        assert_eq!(
            frame_update_order(right_split, full_screen),
            FrameUpdateOrder::PositionThenSize
        );
        assert_eq!(
            managed_frame_update_plan(right_split, full_screen),
            ManagedFrameUpdatePlan::PositionSizePosition
        );
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CGWindowSnapshot {
    pub(crate) window_id: u32,
    pub(crate) owner_pid: pid_t,
    title: Option<String>,
    pub(crate) frame: Frame,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct MouseEventTarget {
    pub(crate) window_id: Option<u32>,
    pub(crate) pid: Option<pid_t>,
}

const CG_MOUSE_EVENT_RECEIVING_WINDOW: u32 = 92;
const CG_EVENT_TARGET_UNIX_PROCESS_ID: u32 = 40;

pub(crate) unsafe fn mouse_event_target(event: id) -> MouseEventTarget {
    let number: i64 = msg_send![event, windowNumber];
    let cg: CGEventRef = msg_send![event, CGEvent];
    // The event can name the receiving window even when its native resize
    // grip lies outside the window's rectangular bounds.
    let window_id = (!cg.is_null())
        .then(|| CGEventGetIntegerValueField(cg, CG_MOUSE_EVENT_RECEIVING_WINDOW))
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id != 0)
        .or_else(|| u32::try_from(number).ok().filter(|id| *id != 0));
    let pid = (!cg.is_null())
        .then(|| CGEventGetIntegerValueField(cg, CG_EVENT_TARGET_UNIX_PROCESS_ID))
        .and_then(|pid| pid_t::try_from(pid).ok())
        .filter(|pid| *pid > 0);
    MouseEventTarget { window_id, pid }
}

/// Construct, inspect and release an event without posting it or sending input.
pub(crate) unsafe fn smoke_mouse_event_target() -> Result<(), String> {
    let cg = CGEventCreateMouseEvent(ptr::null(), 1, CGPoint { x: 100.0, y: 100.0 }, 0);
    if cg.is_null() {
        return Err("could not create an unposted mouse-event probe".into());
    }
    CGEventSetIntegerValueField(cg, 91, 100002); // geometric window underneath
    CGEventSetIntegerValueField(cg, CG_MOUSE_EVENT_RECEIVING_WINDOW, 100001);
    CGEventSetIntegerValueField(cg, CG_EVENT_TARGET_UNIX_PROCESS_ID, 12345);
    let event: id = msg_send![class!(NSEvent), eventWithCGEvent: cg];
    let result = if event == nil {
        Err("could not wrap an unposted mouse event".into())
    } else {
        let target = mouse_event_target(event);
        if target.window_id == Some(100001) && target.pid == Some(12345) {
            Ok(())
        } else {
            Err("resize targeting selected the geometric window behind its receiver".into())
        }
    };
    CFRelease(cg as CFTypeRef);
    result
}

pub(crate) fn pointer_window(
    snapshots: &[CGWindowSnapshot],
    cursor: (f64, f64),
    target: MouseEventTarget,
    own_pid: pid_t,
    tracked: impl Fn(&CGWindowSnapshot) -> bool,
) -> Option<&CGWindowSnapshot> {
    if let Some(id) = target.window_id {
        // An explicit untracked/vanished target must not fall through to a
        // different window underneath it. Manager eligibility is checked later.
        return snapshots
            .iter()
            .find(|s| s.window_id == id && s.owner_pid != own_pid);
    }
    snapshots.iter().find(|s| {
        if s.owner_pid == own_pid || target.pid.is_some_and(|pid| pid != s.owner_pid) {
            return false;
        }
        // Preserve front-to-back order, including untracked occluding windows.
        // Only tracked owners get the narrow native resize-grip fallback.
        let margin = if tracked(s) { 6.0 } else { 0.0 };
        cursor.0 >= s.frame.x - margin
            && cursor.0 < s.frame.x + s.frame.width + margin
            && cursor.1 >= s.frame.y - margin
            && cursor.1 < s.frame.y + s.frame.height + margin
    })
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DisplayTopologyFingerprint {
    pub(crate) screens: Vec<(u32, [i64; 4], [i64; 4])>,
    pub(crate) windows: Vec<(pid_t, Option<u32>, [i64; 4], bool)>,
}

impl DisplayTopologyFingerprint {
    pub(crate) fn all_managed_windows_visible(&self) -> bool {
        self.windows.iter().all(|(_, _, _, visible)| *visible)
    }
}

pub(crate) unsafe fn cg_window_snapshots() -> Vec<CGWindowSnapshot> {
    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    let list = CGWindowListCopyWindowInfo(
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
        0,
    );
    if list.is_null() {
        return Vec::new();
    }

    let count = CFArrayGetCount(list as CFArrayRef);
    let mut snapshots = Vec::new();

    for index in 0..count {
        let dict = CFArrayGetValueAtIndex(list as CFArrayRef, index) as id;
        if dict == nil {
            continue;
        }

        let layer = nsdict_i64(dict, "kCGWindowLayer").unwrap_or_default();
        if !(0..=19).contains(&layer) {
            continue;
        }

        let Some(window_id) =
            nsdict_i64(dict, "kCGWindowNumber").and_then(|value| u32::try_from(value).ok())
        else {
            continue;
        };
        let Some(owner_pid) = nsdict_i64(dict, "kCGWindowOwnerPID").map(|value| value as pid_t)
        else {
            continue;
        };
        let Some(frame) = nsdict_bounds(dict, "kCGWindowBounds") else {
            continue;
        };

        snapshots.push(CGWindowSnapshot {
            window_id,
            owner_pid,
            title: nsdict_string(dict, "kCGWindowName"),
            frame,
        });
    }

    CFRelease(list as CFTypeRef);
    snapshots
}

fn topology_frame_key(frame: Frame) -> [i64; 4] {
    [frame.x, frame.y, frame.width, frame.height].map(|value| (value * 2.0).round() as i64)
}

pub(crate) unsafe fn display_topology_fingerprint(
    windows: &[ManagedWindow],
) -> DisplayTopologyFingerprint {
    let mut screens: Vec<(u32, [i64; 4], [i64; 4])> = screen_infos()
        .into_iter()
        .map(|screen| {
            (
                screen.display_id,
                topology_frame_key(screen.frame),
                topology_frame_key(screen.physical_frame),
            )
        })
        .collect();
    screens.sort_unstable();

    let snapshots = cg_window_snapshots();
    let mut window_fingerprints = Vec::with_capacity(windows.len());
    for window in windows {
        let snapshot = window.window_id.and_then(|window_id| {
            snapshots.iter().find(|snapshot| {
                snapshot.owner_pid == window.pid && snapshot.window_id == window_id
            })
        });
        let visible = window.window_id.is_none() || snapshot.is_some();
        let frame = snapshot.map_or(window.frame, |snapshot| snapshot.frame);
        window_fingerprints.push((
            window.pid,
            window.window_id,
            topology_frame_key(frame),
            visible,
        ));
    }
    window_fingerprints.sort_unstable();

    DisplayTopologyFingerprint {
        screens,
        windows: window_fingerprints,
    }
}

pub(crate) fn on_screen_window_id_for(
    snapshots: &[CGWindowSnapshot],
    pid: pid_t,
    frame: Frame,
    title: &str,
) -> Option<u32> {
    let pid_snapshots: Vec<&CGWindowSnapshot> = snapshots
        .iter()
        .filter(|snapshot| snapshot.owner_pid == pid)
        .collect();

    if pid_snapshots.len() == 1 {
        return Some(pid_snapshots[0].window_id);
    }

    pid_snapshots
        .iter()
        .filter_map(|snapshot| {
            let frame_score = frame_delta(snapshot.frame, frame);
            let overlap = intersection_area(snapshot.frame, frame);
            let min_area = (snapshot.frame.width * snapshot.frame.height)
                .min(frame.width * frame.height)
                .max(1.0);
            if overlap / min_area < 0.65 && frame_score > 80.0 {
                return None;
            }

            let title_matches = snapshot.title.as_deref() == Some(title);
            Some((frame_score, !title_matches, snapshot.window_id))
        })
        .min_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
        })
        .map(|(_, _, window_id)| window_id)
}

#[cfg(test)]
mod on_screen_window_tests {
    use super::*;

    pub(crate) fn snapshot(
        window_id: u32,
        owner_pid: pid_t,
        title: &str,
        frame: Frame,
    ) -> CGWindowSnapshot {
        CGWindowSnapshot {
            window_id,
            owner_pid,
            title: Some(title.to_string()),
            frame,
        }
    }

    #[test]
    fn native_resize_grips_keep_the_front_owner_over_a_window_underneath() {
        let front = Frame {
            x: 100.0,
            y: 100.0,
            width: 300.0,
            height: 200.0,
        };
        let back = Frame {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 700.0,
        };
        let windows = [
            snapshot(42, 11, "front", front),
            snapshot(43, 22, "back", back),
        ];
        for cursor in [
            (99.0, 150.0),
            (401.0, 150.0),
            (200.0, 99.0),
            (200.0, 301.0),
            (99.0, 99.0),
            (401.0, 99.0),
            (99.0, 301.0),
            (401.0, 301.0),
        ] {
            assert_eq!(
                pointer_window(&windows, cursor, MouseEventTarget::default(), 99, |_| true)
                    .map(|s| s.window_id),
                Some(42),
                "resize grip {cursor:?}"
            );
        }
        assert_eq!(
            pointer_window(
                &windows,
                (90.0, 150.0),
                MouseEventTarget::default(),
                99,
                |_| true
            )
            .map(|s| s.window_id),
            Some(43)
        );
    }

    #[test]
    fn mouse_recipient_beats_geometric_overlap_and_never_falls_through() {
        let frame = Frame {
            x: 100.0,
            y: 100.0,
            width: 300.0,
            height: 200.0,
        };
        let windows = [
            snapshot(42, 11, "front", frame),
            snapshot(43, 22, "back", frame),
        ];
        // The event can legitimately target either overlapping owner; a click
        // on the lower owner's exposed area must not be stolen by grip padding.
        for owner in [42, 43] {
            let target = MouseEventTarget {
                window_id: Some(owner),
                pid: None,
            };
            assert_eq!(
                pointer_window(&windows, (90.0, 150.0), target, 99, |_| true).map(|s| s.window_id),
                Some(owner)
            );
        }
        let vanished = MouseEventTarget {
            window_id: Some(1234),
            pid: None,
        };
        assert!(pointer_window(&windows, (150.0, 150.0), vanished, 99, |_| true).is_none());
    }

    #[test]
    fn pointer_fallback_preserves_occlusion_and_target_process() {
        let frame = Frame {
            x: 100.0,
            y: 100.0,
            width: 300.0,
            height: 200.0,
        };
        let windows = [
            snapshot(42, 11, "untracked occluder", frame),
            snapshot(43, 22, "tracked", frame),
        ];
        let tracked = |s: &CGWindowSnapshot| s.window_id == 43;
        assert_eq!(
            pointer_window(
                &windows,
                (150.0, 150.0),
                MouseEventTarget::default(),
                99,
                tracked
            )
            .map(|s| s.window_id),
            Some(42)
        );
        assert_eq!(
            pointer_window(
                &windows,
                (99.0, 150.0),
                MouseEventTarget::default(),
                99,
                tracked
            )
            .map(|s| s.window_id),
            Some(43)
        );
        let target = MouseEventTarget {
            window_id: None,
            pid: Some(22),
        };
        assert_eq!(
            pointer_window(&windows, (150.0, 150.0), target, 99, tracked).map(|s| s.window_id),
            Some(43)
        );
        let absent = MouseEventTarget {
            window_id: None,
            pid: Some(33),
        };
        assert!(pointer_window(&windows, (150.0, 150.0), absent, 99, tracked).is_none());
    }

    #[test]
    fn own_panels_cannot_become_native_interaction_owners() {
        let frame = Frame {
            x: 100.0,
            y: 100.0,
            width: 300.0,
            height: 200.0,
        };
        let windows = [
            snapshot(42, 99, "own panel", frame),
            snapshot(43, 22, "owner", frame),
        ];
        assert_eq!(
            pointer_window(
                &windows,
                (150.0, 150.0),
                MouseEventTarget::default(),
                99,
                |_| true
            )
            .map(|s| s.window_id),
            Some(43)
        );
        let own = MouseEventTarget {
            window_id: Some(42),
            pid: None,
        };
        assert!(pointer_window(&windows, (150.0, 150.0), own, 99, |_| true).is_none());
    }

    #[test]
    pub(crate) fn matches_a_visible_window_by_pid_and_frame() {
        let frame = Frame {
            x: 100.0,
            y: 80.0,
            width: 900.0,
            height: 700.0,
        };
        let snapshots = [snapshot(42, 123, "Editor", frame)];

        assert_eq!(
            on_screen_window_id_for(&snapshots, 123, frame, "Editor"),
            Some(42)
        );
    }

    #[test]
    fn single_pid_snapshot_is_unambiguous_during_animation() {
        let snapshots = [snapshot(
            42,
            123,
            "Editor",
            Frame {
                x: 0.0,
                y: 0.0,
                width: 900.0,
                height: 700.0,
            },
        )];
        // A single on-screen window for the process remains identifiable while
        // AX and CG report different transient frames during an app animation.
        let off_space_frame = Frame {
            x: 1200.0,
            y: 0.0,
            width: 900.0,
            height: 700.0,
        };

        assert_eq!(
            on_screen_window_id_for(&snapshots, 123, off_space_frame, "Editor"),
            Some(42)
        );
    }

    #[test]
    fn exact_frame_beats_a_stale_title_match() {
        let exact_frame = Frame {
            x: 100.0,
            y: 80.0,
            width: 900.0,
            height: 700.0,
        };
        let snapshots = [
            snapshot(42, 123, "Old project", exact_frame),
            snapshot(
                43,
                123,
                "New project",
                Frame {
                    x: 120.0,
                    y: 80.0,
                    width: 900.0,
                    height: 700.0,
                },
            ),
        ];

        assert_eq!(
            on_screen_window_id_for(&snapshots, 123, exact_frame, "New project"),
            Some(42)
        );
    }

    #[test]
    pub(crate) fn multiple_pid_snapshots_still_require_frame_match() {
        let snapshots = [
            snapshot(
                42,
                123,
                "Editor",
                Frame {
                    x: 0.0,
                    y: 0.0,
                    width: 900.0,
                    height: 700.0,
                },
            ),
            snapshot(
                43,
                123,
                "Editor 2",
                Frame {
                    x: 1000.0,
                    y: 0.0,
                    width: 900.0,
                    height: 700.0,
                },
            ),
        ];
        // Far enough from both snapshots that neither frame overlaps meaningfully.
        let off_space_frame = Frame {
            x: 2000.0,
            y: 0.0,
            width: 900.0,
            height: 700.0,
        };

        assert_eq!(
            on_screen_window_id_for(&snapshots, 123, off_space_frame, "Editor"),
            None
        );
    }
}

pub(crate) fn frame_delta(a: Frame, b: Frame) -> f64 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.width - b.width).abs() + (a.height - b.height).abs()
}

pub(crate) fn chrome_bucket(pid: pid_t, bundle_id: Option<&String>) -> (pid_t, Option<String>) {
    (pid, bundle_id.cloned())
}

pub(crate) fn chrome_identity_counts(
    identities: &[ChromeIdentity],
) -> HashMap<(pid_t, Option<String>), usize> {
    let mut counts = HashMap::new();
    for identity in identities {
        *counts
            .entry(chrome_bucket(
                identity.key.pid,
                identity.key.bundle_id.as_ref(),
            ))
            .or_insert(0) += 1;
    }
    counts
}

pub(crate) fn managed_window_counts(
    windows: &[ManagedWindow],
) -> HashMap<(pid_t, Option<String>), usize> {
    let mut counts = HashMap::new();
    for window in windows {
        *counts
            .entry(chrome_bucket(window.pid, window.bundle_id.as_ref()))
            .or_insert(0) += 1;
    }
    counts
}

pub(crate) fn same_chrome_candidate(previous: &ChromeIdentity, current: &ManagedWindow) -> bool {
    if previous.key.pid != current.pid || previous.key.bundle_id != current.bundle_id {
        return false;
    }

    // Different public CGWindowIDs are distinct windows. Treating them as identity churn can
    // rewrite split state onto a same-process window on another Space with the same geometry.
    if matches!(
        (previous.key.window_id, current.window_id),
        (Some(previous_id), Some(current_id)) if previous_id != current_id
    ) {
        return false;
    }

    let overlap = intersection_area(previous.frame, current.frame);
    let min_area = (previous.frame.width * previous.frame.height)
        .min(current.frame.width * current.frame.height)
        .max(1.0);
    let overlap_ratio = overlap / min_area;
    let delta = frame_delta(previous.frame, current.frame);

    overlap_ratio >= 0.82 || delta <= 80.0
}

pub(crate) fn chrome_match_score(previous: &ChromeIdentity, current: &ManagedWindow) -> f64 {
    let mut score = frame_delta(previous.frame, current.frame);
    if previous.key.window_id == current.window_id {
        score -= 10_000.0;
    }
    score
}

pub(crate) unsafe fn window_id_for_ax_window(
    element: AXUIElementRef,
    pid: pid_t,
    frame: Frame,
    title: &str,
) -> Option<u32> {
    native_window_id(element).or_else(|| {
        let snapshots = cg_window_snapshots();
        on_screen_window_id_for(&snapshots, pid, frame, title)
    })
}

pub(crate) unsafe fn cg_window_is_on_screen(pid: pid_t, window_id: u32) -> bool {
    cg_window_snapshots()
        .iter()
        .any(|snapshot| snapshot.owner_pid == pid && snapshot.window_id == window_id)
}

pub(crate) unsafe fn order_window_front_without_focus(window_id: u32) -> bool {
    const SLS_ORDER_ABOVE: c_int = 1;
    SLSOrderWindow(SLSMainConnectionID(), window_id, SLS_ORDER_ABOVE, 0) == 0
}

pub(crate) unsafe fn managed_cg_geometry_changed(windows: &[ManagedWindow]) -> bool {
    let snapshots = cg_window_snapshots();
    windows.iter().any(|window| {
        let Some(window_id) = window.window_id else {
            return false;
        };
        snapshots
            .iter()
            .find(|snapshot| snapshot.owner_pid == window.pid && snapshot.window_id == window_id)
            .is_none_or(|snapshot| frame_needs_update(window.frame, snapshot.frame))
    })
}

pub(crate) unsafe fn main_screen_height() -> f64 {
    let screens: id = msg_send![class!(NSScreen), screens];
    let count: usize = msg_send![screens, count];
    let mut fallback = 0.0_f64;

    for index in 0..count {
        let screen: id = msg_send![screens, objectAtIndex: index];
        let frame: NSRect = msg_send![screen, frame];
        if frame.origin.x.abs() < 0.5 && frame.origin.y.abs() < 0.5 {
            return frame.size.height;
        }
        if index == 0 {
            fallback = frame.origin.y + frame.size.height;
        }
    }

    fallback
}

pub(crate) unsafe fn discover_window_inventory(
    config: &AppConfig,
    floating_windows: &HashSet<PersistentWindowKey>,
) -> (Vec<ManagedWindow>, Vec<ManagedWindow>) {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let apps: id = msg_send![workspace, runningApplications];
    let count: usize = msg_send![apps, count];
    let current_pid = std::process::id() as pid_t;
    let cg_windows = cg_window_snapshots();
    let mut claimed_cg_window_ids = HashSet::new();
    let mut windows = Vec::new();
    let mut floating = Vec::new();

    for index in 0..count {
        let app: id = msg_send![apps, objectAtIndex: index];
        let pid: pid_t = msg_send![app, processIdentifier];
        let policy: c_long = msg_send![app, activationPolicy];

        if pid == current_pid {
            continue;
        }

        let bundle_id = app_bundle_id(app);
        let app_display_name = app_name(app);
        // This system service renders cursor accessories (Caps Lock/input
        // source UI), never independent application client windows.
        if is_cursor_accessory_service(bundle_id.as_deref()) {
            continue;
        }

        // Accessory apps (policy != 0) are skipped unless they are explicitly opted in:
        // Steam's visible windows live in the accessory "Steam Helper" process, and other
        // helper-style apps can opt into tracking through explicit rules. An
        // ignore/floating rule gives eligible accessory windows floating chrome;
        // per-window rules below still determine whether each owner enters tiling.
        if policy != 0
            && !accessory_policy_allows_management(
                config,
                bundle_id.as_deref(),
                app_display_name.as_deref(),
            )
        {
            continue;
        }

        let app_ax = AXUIElementCreateApplication(pid);
        if app_ax.is_null() {
            continue;
        }

        let mut value: CFTypeRef = ptr::null();
        let mut windows_missing =
            AXUIElementCopyAttributeValue(app_ax, ax_string("AXWindows"), &mut value) != 0
                || value.is_null();
        if !windows_missing && CFArrayGetCount(value as CFArrayRef) == 0 {
            windows_missing = true;
        }
        if windows_missing {
            // Chromium/CEF and Electron apps (like Steam Helper) expose no AX windows until
            // manual accessibility and the enhanced UI are enabled on the application element.
            if !value.is_null() {
                CFRelease(value);
                value = ptr::null();
            }
            let _ = AXUIElementSetAttributeValue(
                app_ax,
                ax_string("AXManualAccessibility"),
                kCFBooleanTrue as CFTypeRef,
            );
            let _ = AXUIElementSetAttributeValue(
                app_ax,
                ax_string("AXEnhancedUserInterface"),
                kCFBooleanTrue as CFTypeRef,
            );
            if AXUIElementCopyAttributeValue(app_ax, ax_string("AXWindows"), &mut value) != 0
                || value.is_null()
            {
                CFRelease(app_ax as CFTypeRef);
                continue;
            }
        }

        let candidates = decoration_window_candidates(value as CFArrayRef);
        let app_has_document_windows = candidates.0.iter().copied().any(|element| {
            !element.is_null()
                && is_tilable_window(app, element)
                && ax_attribute_has_value(element, "AXDocument")
        });
        for &element in &candidates.0 {
            if element.is_null() || !is_trackable_window(element) {
                continue;
            }
            let candidate_has_document = ax_attribute_has_value(element, "AXDocument");
            let decoration_only = is_auxiliary_window(element)
                || !is_tilable_window(app, element)
                || !should_manage_window_kind(app_has_document_windows, candidate_has_document);

            let Some(frame) = ax_frame(element) else {
                continue;
            };

            let raw_title = ax_string_value(element, "AXTitle")
                .filter(|title| !title.is_empty())
                .or_else(|| app_display_name.clone())
                .unwrap_or_else(|| "Untitled".to_string());
            // AXWindows includes other Spaces. Prefer the native AX→CG identity and reject
            // off-Space AX elements before using frame/title inference as a compatibility fallback.
            let native_id = native_window_id(element);
            let window_id = if let Some(native_id) =
                native_id.filter(|id| !decoration_only || !claimed_cg_window_ids.contains(id))
            {
                cg_windows
                    .iter()
                    .any(|snapshot| snapshot.owner_pid == pid && snapshot.window_id == native_id)
                    .then_some(native_id)
            } else {
                let available: Vec<CGWindowSnapshot> = cg_windows
                    .iter()
                    .filter(|snapshot| !claimed_cg_window_ids.contains(&snapshot.window_id))
                    .cloned()
                    .collect();
                if decoration_only {
                    // An attached AX sheet may report its parent's CG ID. Only
                    // claim a different surface when its actual frame matches.
                    available
                        .iter()
                        .find(|s| s.owner_pid == pid && !frame_needs_update(s.frame, frame))
                        .map(|s| s.window_id)
                } else {
                    on_screen_window_id_for(&available, pid, frame, &raw_title)
                }
            };
            let Some(window_id) = window_id else {
                continue;
            };
            if !claimed_cg_window_ids.insert(window_id) {
                continue;
            }
            let title = normalize_window_title(
                &raw_title,
                bundle_id.as_deref(),
                app_display_name.as_deref(),
            );
            let persistent_key = PersistentWindowKey {
                bundle_id: bundle_id.clone(),
                window_id: Some(window_id),
                title: title.clone(),
            };
            let action = rule_action_for_window(
                config,
                bundle_id.as_deref(),
                app_display_name.as_deref(),
                &raw_title,
            );
            let is_floating = decoration_only
                || starts_floating(action, floating_windows.contains(&persistent_key));
            let (min_width, min_height) = if is_floating {
                (60.0, 40.0)
            } else {
                (220.0, 140.0)
            };
            if frame.width < min_width || frame.height < min_height {
                continue;
            }

            CFRetain(element as CFTypeRef);
            let window = ManagedWindow {
                pid,
                bundle_id: bundle_id.clone(),
                window_id: Some(window_id),
                title,
                frame,
                element,
                manager_index: 0,
                decoration_only,
            };
            if is_floating {
                floating.push(window);
            } else {
                windows.push(window);
            }
        }

        CFRelease(value);
        CFRelease(app_ax as CFTypeRef);
    }

    windows.sort_by(|a, b| {
        if (a.frame.y - b.frame.y).abs() > 8.0 {
            a.frame.y.total_cmp(&b.frame.y)
        } else {
            a.frame.x.total_cmp(&b.frame.x)
        }
    });

    (windows, floating)
}

pub(crate) unsafe fn running_application_pids() -> HashSet<pid_t> {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let apps: id = msg_send![workspace, runningApplications];
    let count: usize = msg_send![apps, count];
    let mut pids = HashSet::with_capacity(count);

    for index in 0..count {
        let app: id = msg_send![apps, objectAtIndex: index];
        let pid: pid_t = msg_send![app, processIdentifier];
        pids.insert(pid);
    }

    pids
}

pub(crate) unsafe fn frontmost_application_pid() -> Option<pid_t> {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let app: id = msg_send![workspace, frontmostApplication];
    (app != nil).then(|| msg_send![app, processIdentifier])
}

pub(crate) unsafe fn discover_frontmost_focus() -> Option<ManagedWindow> {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let app: id = msg_send![workspace, frontmostApplication];
    if app == nil {
        return None;
    }

    let pid: pid_t = msg_send![app, processIdentifier];
    if pid == std::process::id() as pid_t {
        return None;
    }

    let app_ax = AXUIElementCreateApplication(pid);
    if app_ax.is_null() {
        return None;
    }

    let element = copy_focused_window(app_ax);
    CFRelease(app_ax as CFTypeRef);
    let element = element?;
    let frame = ax_frame(element).unwrap_or_default();
    let app_display_name = app_name(app);
    let raw_title = ax_string_value(element, "AXTitle")
        .filter(|title| !title.is_empty())
        .or_else(|| app_display_name.clone())
        .unwrap_or_else(|| "Untitled".to_string());
    let bundle_id = app_bundle_id(app);
    Some(ManagedWindow {
        pid,
        bundle_id: bundle_id.clone(),
        window_id: window_id_for_ax_window(element, pid, frame, &raw_title),
        title: normalize_window_title(
            &raw_title,
            bundle_id.as_deref(),
            app_display_name.as_deref(),
        ),
        frame,
        element,
        manager_index: 0,
        decoration_only: is_auxiliary_window(element),
    })
}

/// Retained window for the actual focused control, then app window fallbacks.
/// Auxiliary panels/sheets can own the control while AXFocusedWindow still
/// names the document. Only focus reconciliation calls this, never drag sampling.
pub(crate) unsafe fn copy_focused_window(app: AXUIElementRef) -> Option<AXUIElementRef> {
    if let Some(mut current) = copy_ax_element(app, "AXFocusedUIElement") {
        for _ in 0..12 {
            if matches!(
                ax_string_value(current, "AXRole").as_deref(),
                Some("AXWindow" | "AXSheet" | "AXDialog" | "AXAlert")
            ) {
                return Some(current);
            }
            let parent = copy_ax_element(current, "AXParent");
            if let Some(parent) = parent {
                CFRelease(current as CFTypeRef);
                current = parent;
            } else {
                let window = copy_ax_element(current, "AXWindow");
                CFRelease(current as CFTypeRef);
                if window.is_some() {
                    return window;
                }
                current = ptr::null();
                break;
            }
        }
        if !current.is_null() {
            CFRelease(current as CFTypeRef);
        }
    }
    copy_ax_element(app, "AXFocusedWindow").or_else(|| copy_ax_element(app, "AXMainWindow"))
}

unsafe fn copy_ax_element(element: AXUIElementRef, attribute: &str) -> Option<AXUIElementRef> {
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut value) != 0
        || value.is_null()
    {
        if !value.is_null() {
            CFRelease(value);
        }
        return None;
    }
    Some(value as AXUIElementRef)
}

pub(crate) unsafe fn discover_frontmost_window() -> Option<ManagedWindow> {
    discover_frontmost_focus()
}

fn should_manage_window_kind(app_has_document_windows: bool, candidate_has_document: bool) -> bool {
    !app_has_document_windows || candidate_has_document
}

pub(crate) unsafe fn is_tilable_window(_app: id, element: AXUIElementRef) -> bool {
    is_trackable_window(element)
        && !is_auxiliary_window(element)
        && ax_attribute_settable(element, "AXPosition")
        && ax_attribute_settable(element, "AXSize")
}

pub(crate) unsafe fn is_trackable_window(element: AXUIElementRef) -> bool {
    if ax_bool(element, "AXMinimized").unwrap_or(false)
        || ax_bool(element, "AXFullScreen").unwrap_or(false)
    {
        return false;
    }

    let kind = decoration_window_kind(
        ax_string_value(element, "AXRole").as_deref(),
        ax_string_value(element, "AXSubrole").as_deref(),
        ax_bool(element, "AXModal").unwrap_or(false),
    );
    let Some(auxiliary) = kind else {
        return false;
    };
    let native_controls = ["AXCloseButton", "AXDefaultButton", "AXCancelButton"]
        .iter()
        .any(|attr| ax_attribute_is_element(element, attr));
    let movable = ax_attribute_settable(element, "AXPosition");
    let titled = ax_string_value(element, "AXTitle").is_some_and(|title| !title.trim().is_empty());
    let focusable = ax_attribute_settable(element, "AXMain")
        || ax_attribute_settable(element, "AXFocused")
        || ax_bool(element, "AXModal").unwrap_or(false);
    if accepts_interactive_window(
        auxiliary,
        movable,
        titled,
        native_controls,
        false,
        focusable,
    ) {
        return true;
    }
    accepts_interactive_window(
        auxiliary,
        movable,
        titled,
        native_controls,
        has_actionable_window_content(element),
        focusable,
    )
}

fn accepts_interactive_window(
    auxiliary: bool,
    movable: bool,
    titled: bool,
    native_controls: bool,
    actionable: bool,
    focusable: bool,
) -> bool {
    // Cursor accessories can expose buttons (Caps Lock/input-source actions).
    // Actionable descendants alone do not make a nonactivating HUD a client.
    native_controls || (focusable && (actionable || (!auxiliary && movable && titled)))
}

fn is_cursor_accessory_service(bundle_id: Option<&str>) -> bool {
    bundle_id == Some("com.apple.TextInputUI.xpc.CursorUIViewService")
}

unsafe fn has_actionable_window_content(window: AXUIElementRef) -> bool {
    let mut pending = std::collections::VecDeque::from([(window, 0)]);
    CFRetain(window as CFTypeRef);
    let mut visited = 0;
    let mut actionable = false;
    while let Some((element, depth)) = pending.pop_front() {
        visited += 1;
        let role = ax_string_value(element, "AXRole");
        if matches!(
            role.as_deref(),
            Some(
                "AXButton"
                    | "AXCheckBox"
                    | "AXRadioButton"
                    | "AXTextField"
                    | "AXTextArea"
                    | "AXComboBox"
                    | "AXPopUpButton"
                    | "AXSlider"
                    | "AXIncrementor"
            )
        ) {
            actionable = true;
        }
        if !actionable && depth < 4 && visited < 64 {
            let mut children: CFTypeRef = ptr::null();
            if AXUIElementCopyAttributeValue(element, ax_string("AXChildren"), &mut children) == 0
                && !children.is_null()
            {
                for index in 0..CFArrayGetCount(children as CFArrayRef).min(64) {
                    if visited + pending.len() >= 64 {
                        break;
                    }
                    let child =
                        CFArrayGetValueAtIndex(children as CFArrayRef, index) as AXUIElementRef;
                    if !child.is_null() {
                        CFRetain(child as CFTypeRef);
                        pending.push_back((child, depth + 1));
                    }
                }
            }
            if !children.is_null() {
                CFRelease(children);
            }
        }
        CFRelease(element as CFTypeRef);
        if actionable {
            break;
        }
    }
    for (element, _) in pending {
        CFRelease(element as CFTypeRef);
    }
    actionable
}

// Some providers expose sheets as their own AX role; AppKit alerts usually
// use AXWindow with AXDialog/AXSystemDialog subroles. Menus/tooltips stay out.
fn decoration_window_kind(role: Option<&str>, subrole: Option<&str>, modal: bool) -> Option<bool> {
    match role {
        Some("AXSheet" | "AXDialog" | "AXAlert") => Some(true),
        Some("AXWindow") if modal => Some(true),
        Some("AXWindow") => match subrole {
            Some("AXStandardWindow") => Some(false),
            Some("AXDialog" | "AXSystemDialog" | "AXFloatingWindow") => Some(true),
            _ => None,
        },
        _ => None,
    }
}

unsafe fn is_auxiliary_window(element: AXUIElementRef) -> bool {
    decoration_window_kind(
        ax_string_value(element, "AXRole").as_deref(),
        ax_string_value(element, "AXSubrole").as_deref(),
        ax_bool(element, "AXModal").unwrap_or(false),
    ) == Some(true)
}

struct DecorationCandidates(Vec<AXUIElementRef>);
impl Drop for DecorationCandidates {
    fn drop(&mut self) {
        for &element in &self.0 {
            unsafe {
                CFRelease(element as CFTypeRef);
            }
        }
    }
}

unsafe fn decoration_window_candidates(windows: CFArrayRef) -> DecorationCandidates {
    let mut result = DecorationCandidates(Vec::new());
    let mut pending = std::collections::VecDeque::new();
    for index in 0..CFArrayGetCount(windows).min(256) {
        let element = CFArrayGetValueAtIndex(windows, index) as AXUIElementRef;
        if !element.is_null() {
            CFRetain(element as CFTypeRef);
            pending.push_back((element, 0));
        }
    }
    while let Some((element, depth)) = pending.pop_front() {
        if result
            .0
            .iter()
            .any(|&other| ax_elements_equal(other, element))
            || result.0.len() >= 256
        {
            CFRelease(element as CFTypeRef);
            continue;
        }
        result.0.push(element);
        if depth >= 4 {
            continue;
        }
        for attribute in ["AXSheets", "AXChildren"] {
            let mut children: CFTypeRef = ptr::null();
            if AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut children) != 0
                || children.is_null()
            {
                continue;
            }
            for index in 0..CFArrayGetCount(children as CFArrayRef).min(128) {
                if pending.len() + result.0.len() >= 256 {
                    break;
                }
                let child = CFArrayGetValueAtIndex(children as CFArrayRef, index) as AXUIElementRef;
                if !child.is_null()
                    && matches!(
                        ax_string_value(child, "AXRole").as_deref(),
                        Some("AXWindow" | "AXSheet" | "AXDialog" | "AXAlert")
                    )
                {
                    CFRetain(child as CFTypeRef);
                    pending.push_back((child, depth + 1));
                }
            }
            CFRelease(children);
        }
    }
    result
}

fn starts_floating(action: Option<RuleAction>, manual_floating: bool) -> bool {
    manual_floating || matches!(action, Some(RuleAction::Ignore | RuleAction::Floating))
}

pub(crate) fn is_manageable_accessory_application(bundle_id: Option<&str>) -> bool {
    // Steam's visible windows are owned by the accessory "Steam Helper" process
    // (activationPolicy = accessory); the regular Steam app owns no visible windows.
    bundle_id == Some("com.valvesoftware.steam.helper")
}

pub(crate) fn accessory_policy_allows_management(
    config: &AppConfig,
    bundle_id: Option<&str>,
    app_name: Option<&str>,
) -> bool {
    is_manageable_accessory_application(bundle_id)
        || rule_action_for_window(config, bundle_id, app_name, "").is_some()
}

pub(crate) fn rule_action_for_window(
    config: &AppConfig,
    bundle_id: Option<&str>,
    app_name: Option<&str>,
    title: &str,
) -> Option<RuleAction> {
    config.rules.iter().rev().find_map(|rule| {
        if rule
            .bundle_id
            .as_deref()
            .is_some_and(|expected| Some(expected) != bundle_id)
        {
            return None;
        }
        if rule
            .app_name
            .as_deref()
            .is_some_and(|expected| Some(expected) != app_name)
        {
            return None;
        }
        if rule
            .title_contains
            .as_deref()
            .is_some_and(|needle| !title.contains(needle))
        {
            return None;
        }
        Some(rule.action)
    })
}

#[cfg(test)]
mod application_exclusion_tests {
    use super::*;

    #[test]
    fn display_only_indicators_are_excluded_without_excluding_settings_or_about_dialogs() {
        // A title, role and nominal movement alone do not make a floating HUD
        // interactive (e.g. a Caps Lock indicator). Size is not the criterion.
        assert!(!accepts_interactive_window(
            true, false, false, false, false, false
        ));
        assert!(!accepts_interactive_window(
            true, true, true, false, false, false
        ));
        assert!(!accepts_interactive_window(
            false, false, true, false, false, false
        ));
        // A cursor accessory may contain a clickable Caps Lock action. Even
        // a standard-role, titled/movable wrapper must not qualify on that.
        assert!(!accepts_interactive_window(
            true, true, true, false, true, false
        ));
        assert!(!accepts_interactive_window(
            false, true, true, false, true, false
        ));
        // Ordinary Settings, non-movable About with a close control, and a
        // sheet/alert with actionable content all retain their borders.
        assert!(accepts_interactive_window(
            false, true, true, false, false, true
        ));
        assert!(accepts_interactive_window(
            true, false, true, true, false, false
        ));
        assert!(accepts_interactive_window(
            true, false, false, false, true, true
        ));
        assert!(is_cursor_accessory_service(Some(
            "com.apple.TextInputUI.xpc.CursorUIViewService"
        )));
        assert!(!is_cursor_accessory_service(Some("dev.athas.browser")));
    }

    #[test]
    fn dialogs_alerts_sheets_and_utilities_are_border_clients_while_menus_are_excluded() {
        for (role, subrole, modal) in [
            ("AXWindow", "AXDialog", false),
            ("AXWindow", "AXSystemDialog", false),
            ("AXWindow", "AXFloatingWindow", false),
            ("AXWindow", "AXStandardWindow", true),
            ("AXSheet", "", false),
            ("AXDialog", "", false),
            ("AXAlert", "", false),
        ] {
            assert_eq!(
                decoration_window_kind(Some(role), Some(subrole), modal),
                Some(true)
            );
        }
        assert_eq!(
            decoration_window_kind(Some("AXWindow"), Some("AXStandardWindow"), false),
            Some(false)
        );
        for role in ["AXMenu", "AXMenuItem", "AXPopover", "AXGroup", "AXButton"] {
            assert_eq!(decoration_window_kind(Some(role), None, true), None);
        }
    }

    #[test]
    fn ignored_apps_are_floating_owners_rather_than_discarded() {
        assert!(starts_floating(Some(RuleAction::Ignore), false));
        assert!(starts_floating(Some(RuleAction::Floating), false));
        assert!(starts_floating(Some(RuleAction::Manage), true));
        assert!(!starts_floating(Some(RuleAction::Manage), false));
        assert!(!starts_floating(None, false));
    }

    #[test]
    fn document_apps_exclude_non_document_preferences_and_picker_windows() {
        assert!(should_manage_window_kind(true, true));
        assert!(!should_manage_window_kind(true, false));
    }

    #[test]
    fn apps_without_document_metadata_keep_their_standard_windows() {
        assert!(should_manage_window_kind(false, false));
        assert!(should_manage_window_kind(false, true));
    }

    #[test]
    fn terminal_is_also_present_in_default_ignore_rules() {
        assert_eq!(
            rule_action_for_window(
                &AppConfig::default(),
                Some("com.apple.Terminal"),
                Some("Terminal"),
                "Settings",
            ),
            Some(RuleAction::Ignore)
        );
    }

    #[test]
    fn steam_helper_is_a_built_in_manageable_accessory() {
        assert!(is_manageable_accessory_application(Some(
            "com.valvesoftware.steam.helper"
        )));
        assert!(!is_manageable_accessory_application(Some(
            "com.valvesoftware.steam"
        )));
        assert!(!is_manageable_accessory_application(Some(
            "com.apple.finder"
        )));
        assert!(!is_manageable_accessory_application(None));
    }

    #[test]
    fn steam_helper_passes_the_accessory_policy_gate_by_default() {
        assert!(accessory_policy_allows_management(
            &AppConfig::default(),
            Some("com.valvesoftware.steam.helper"),
            Some("Steam Helper"),
        ));
        assert!(!accessory_policy_allows_management(
            &AppConfig::default(),
            Some("com.example.accessory"),
            Some("Accessory"),
        ));
    }

    #[test]
    fn explicit_manage_rule_opts_in_other_accessory_apps() {
        let mut config = AppConfig::default();
        config.rules.push(WindowRule {
            action: RuleAction::Manage,
            bundle_id: Some("com.example.helper".to_string()),
            app_name: None,
            title_contains: None,
        });

        assert!(accessory_policy_allows_management(
            &config,
            Some("com.example.helper"),
            Some("Example Helper"),
        ));
        assert!(!accessory_policy_allows_management(
            &config,
            Some("com.example.other"),
            Some("Other"),
        ));
    }

    #[test]
    fn ignore_and_floating_rules_opt_in_accessory_tracking() {
        for action in [RuleAction::Ignore, RuleAction::Floating] {
            let mut config = AppConfig::default();
            config.rules.push(WindowRule {
                action,
                bundle_id: Some("com.example.helper".to_string()),
                app_name: None,
                title_contains: None,
            });

            assert!(accessory_policy_allows_management(
                &config,
                Some("com.example.helper"),
                Some("Example Helper"),
            ));
        }
    }

    #[test]
    fn user_ignore_rule_still_wins_for_steam_helper_windows() {
        let mut config = AppConfig::default();
        config.rules.push(WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.valvesoftware.steam.helper".to_string()),
            app_name: None,
            title_contains: None,
        });

        assert_eq!(
            rule_action_for_window(
                &config,
                Some("com.valvesoftware.steam.helper"),
                Some("Steam Helper"),
                "Steam",
            ),
            Some(RuleAction::Ignore),
            "an explicit ignore rule must still exclude opted-in accessory windows"
        );
    }
}

pub(crate) unsafe fn ax_attribute_settable(element: AXUIElementRef, attribute: &str) -> bool {
    let mut settable: u8 = 0;
    AXUIElementIsAttributeSettable(element, ax_string(attribute), &mut settable) == 0
        && settable != 0
}

unsafe fn set_ax_position(element: AXUIElementRef, target: Frame) -> bool {
    let position = CGPoint {
        x: target.x,
        y: target.y,
    };
    let value = AXValueCreate(
        K_AX_VALUE_CGPOINT_TYPE,
        &position as *const _ as *const c_void,
    );
    if value.is_null() {
        return false;
    }
    let succeeded =
        AXUIElementSetAttributeValue(element, ax_string("AXPosition"), value as CFTypeRef) == 0;
    CFRelease(value as CFTypeRef);
    succeeded
}

unsafe fn set_ax_size(element: AXUIElementRef, target: Frame) -> bool {
    let size = CGSize {
        width: target.width,
        height: target.height,
    };
    let value = AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, &size as *const _ as *const c_void);
    if value.is_null() {
        return false;
    }
    let succeeded =
        AXUIElementSetAttributeValue(element, ax_string("AXSize"), value as CFTypeRef) == 0;
    CFRelease(value as CFTypeRef);
    succeeded
}

// While an application's `AXEnhancedUserInterface` attribute is enabled (by assistive
// software such as VoiceOver, or by our own Electron/CEF window-discovery fallback),
// AppKit animates and defers AX-initiated moves and resizes. That turns layout
// enforcement into a seconds-long animation that often settles on the wrong frame.
// Suppressing the attribute for the duration of an automated geometry write makes the
// write apply immediately; the prior value is restored on drop so assistive features
// keep working.
pub(crate) struct EnhancedUserInterfaceSuppression {
    app: AXUIElementRef,
}

impl EnhancedUserInterfaceSuppression {
    pub(crate) unsafe fn for_window(element: AXUIElementRef) -> Self {
        let mut pid: pid_t = 0;
        if AXUIElementGetPid(element, &mut pid) != 0 || pid <= 0 {
            return Self { app: ptr::null() };
        }
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return Self { app: ptr::null() };
        }
        if ax_bool(app, "AXEnhancedUserInterface") != Some(true) {
            CFRelease(app as CFTypeRef);
            return Self { app: ptr::null() };
        }
        let _ = AXUIElementSetAttributeValue(
            app,
            ax_string("AXEnhancedUserInterface"),
            kCFBooleanFalse as CFTypeRef,
        );
        Self { app }
    }
}

impl Drop for EnhancedUserInterfaceSuppression {
    fn drop(&mut self) {
        if self.app.is_null() {
            return;
        }
        unsafe {
            let _ = AXUIElementSetAttributeValue(
                self.app,
                ax_string("AXEnhancedUserInterface"),
                kCFBooleanTrue as CFTypeRef,
            );
            CFRelease(self.app as CFTypeRef);
        }
    }
}

pub(crate) unsafe fn set_ax_frame_from_current(
    element: AXUIElementRef,
    current: Frame,
    target: Frame,
) -> bool {
    if !position_needs_update(current, target) && !size_needs_update(current, target) {
        return true;
    }
    let _enhanced_ui = EnhancedUserInterfaceSuppression::for_window(element);
    set_ax_frame_during_gesture(element, current, target)
}

/// The geometry worker holds enhanced-UI suppression for the whole gesture,
/// rather than doing application AX reads and toggles for every pointer sample.
pub(crate) unsafe fn set_ax_frame_during_gesture(
    element: AXUIElementRef,
    current: Frame,
    target: Frame,
) -> bool {
    let update_position = position_needs_update(current, target);
    let update_size = size_needs_update(current, target);
    if !update_position && !update_size {
        return true;
    }
    match (
        update_position,
        update_size,
        frame_update_order(current, target),
    ) {
        (false, false, _) => true,
        (true, false, _) => set_ax_position(element, target),
        (false, true, _) => set_ax_size(element, target),
        (true, true, FrameUpdateOrder::SizeThenPosition) => {
            set_ax_size(element, target) & set_ax_position(element, target)
        }
        (true, true, FrameUpdateOrder::PositionThenSize) => {
            set_ax_position(element, target) & set_ax_size(element, target)
        }
    }
}

pub(crate) unsafe fn set_ax_managed_frame_from_current(
    element: AXUIElementRef,
    current: Frame,
    target: Frame,
) -> bool {
    let plan = managed_frame_update_plan(current, target);
    if plan == ManagedFrameUpdatePlan::None {
        return true;
    }
    let _enhanced_ui = EnhancedUserInterfaceSuppression::for_window(element);
    match plan {
        ManagedFrameUpdatePlan::None => true,
        ManagedFrameUpdatePlan::Position => set_ax_position(element, target),
        ManagedFrameUpdatePlan::Size => set_ax_size(element, target),
        ManagedFrameUpdatePlan::SizePositionSize => {
            // Moving a still-full-width window to a split edge is clamped by macOS. Shrink
            // first, move, then reassert size because some apps disturb it while moving.
            let first_size = set_ax_size(element, target);
            let position = set_ax_position(element, target);
            let final_size = set_ax_size(element, target);
            first_size && position && final_size
        }
        ManagedFrameUpdatePlan::PositionSizePosition => {
            // The inverse keeps an expanding window inside the screen throughout the update.
            let first_position = set_ax_position(element, target);
            let size = set_ax_size(element, target);
            let final_position = set_ax_position(element, target);
            first_position && size && final_position
        }
    }
}

pub(crate) unsafe fn set_ax_frame(element: AXUIElementRef, frame: Frame) -> bool {
    let current = ax_frame(element).unwrap_or(Frame {
        x: f64::NAN,
        y: f64::NAN,
        width: f64::NAN,
        height: f64::NAN,
    });
    set_ax_frame_from_current(element, current, frame)
}

pub(crate) unsafe fn ax_frame(element: AXUIElementRef) -> Option<Frame> {
    let mut position_value: CFTypeRef = ptr::null();
    let mut size_value: CFTypeRef = ptr::null();

    if AXUIElementCopyAttributeValue(element, ax_string("AXPosition"), &mut position_value) != 0
        || position_value.is_null()
    {
        return None;
    }

    if AXUIElementCopyAttributeValue(element, ax_string("AXSize"), &mut size_value) != 0
        || size_value.is_null()
    {
        CFRelease(position_value);
        return None;
    }

    let mut point = CGPoint::default();
    let mut size = CGSize::default();
    let point_ok = AXValueGetValue(
        position_value as AXValueRef,
        K_AX_VALUE_CGPOINT_TYPE,
        &mut point as *mut _ as *mut c_void,
    );
    let size_ok = AXValueGetValue(
        size_value as AXValueRef,
        K_AX_VALUE_CGSIZE_TYPE,
        &mut size as *mut _ as *mut c_void,
    );

    CFRelease(position_value);
    CFRelease(size_value);

    if point_ok == 0 || size_ok == 0 {
        return None;
    }

    Some(Frame {
        x: point.x,
        y: point.y,
        width: size.width,
        height: size.height,
    })
}

pub(crate) unsafe fn ax_attribute_has_value(element: AXUIElementRef, attribute: &str) -> bool {
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut value) != 0
        || value.is_null()
    {
        return false;
    }
    CFRelease(value);
    true
}

unsafe fn ax_attribute_is_element(element: AXUIElementRef, attribute: &str) -> bool {
    let mut value: CFTypeRef = ptr::null();
    let error = AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut value);
    if value.is_null() {
        return false;
    }
    let is_element =
        error == 0 && core_foundation::base::CFGetTypeID(value) == AXUIElementGetTypeID();
    CFRelease(value);
    is_element
}

pub(crate) unsafe fn ax_string_value(element: AXUIElementRef, attribute: &str) -> Option<String> {
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut value) != 0
        || value.is_null()
    {
        return None;
    }

    let string = cf_string_to_string(value as CFStringRef);
    CFRelease(value);
    string
}

pub(crate) unsafe fn ax_bool(element: AXUIElementRef, attribute: &str) -> Option<bool> {
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut value) != 0
        || value.is_null()
    {
        return None;
    }

    let result = CFBooleanGetValue(value as CFBooleanRef) != 0;
    CFRelease(value);
    Some(result)
}

pub(crate) unsafe fn running_app_name(pid: pid_t) -> Option<String> {
    let app: id =
        msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
    if app == nil { None } else { app_name(app) }
}

pub(crate) unsafe fn app_bundle_id(app: id) -> Option<String> {
    let bundle_id: id = msg_send![app, bundleIdentifier];
    nsstring_to_string(bundle_id)
}

pub(crate) unsafe fn app_name(app: id) -> Option<String> {
    let name: id = msg_send![app, localizedName];
    if name == nil {
        return None;
    }

    nsstring_to_string(name)
}

pub(crate) unsafe fn nsstring_to_string(value: id) -> Option<String> {
    if value == nil {
        return None;
    }

    let utf8: *const c_char = msg_send![value, UTF8String];
    if utf8.is_null() {
        None
    } else {
        Some(CStr::from_ptr(utf8).to_string_lossy().into_owned())
    }
}

pub(crate) unsafe fn cf_string_to_string(string: CFStringRef) -> Option<String> {
    if string.is_null() {
        return None;
    }

    let length = CFStringGetLength(string);
    let max_size = CFStringGetMaximumSizeForEncoding(length, K_CFSTRING_ENCODING_UTF8) + 1;
    let mut buffer = vec![0_i8; max_size as usize];

    if CFStringGetCString(
        string,
        buffer.as_mut_ptr(),
        max_size,
        K_CFSTRING_ENCODING_UTF8,
    ) == 0
    {
        return None;
    }

    Some(
        CStr::from_ptr(buffer.as_ptr())
            .to_string_lossy()
            .into_owned(),
    )
}

pub(crate) unsafe fn ax_string(value: &str) -> CFStringRef {
    thread_local! {
        static AX_STRINGS: RefCell<HashMap<String, CFStringRef>> = RefCell::new(HashMap::new());
    }

    AX_STRINGS.with(|strings| {
        let mut strings = strings.borrow_mut();
        if let Some(string) = strings.get(value) {
            return *string;
        }

        let c_string = CString::new(value).expect("AX attribute names never contain NUL bytes");
        let string =
            CFStringCreateWithCString(ptr::null(), c_string.as_ptr(), K_CFSTRING_ENCODING_UTF8);
        strings.insert(value.to_string(), string);
        string
    })
}

pub(crate) unsafe fn activate_app(pid: pid_t) {
    let app: id =
        msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
    if app != nil {
        let _: BOOL = msg_send![app, activateWithOptions: 1_u64];
    }
}

pub(crate) unsafe fn request_accessibility_trust() -> bool {
    let key = NSString::alloc(nil).init_str("AXTrustedCheckOptionPrompt");
    let value: id = msg_send![class!(NSNumber), numberWithBool: YES];
    let options: id = msg_send![class!(NSDictionary), dictionaryWithObject: value forKey: key];
    AXIsProcessTrustedWithOptions(options as CFTypeRef) != 0
}

pub(crate) unsafe fn show_accessibility_alert() {
    let alert: id = msg_send![class!(NSAlert), alloc];
    let alert: id = msg_send![alert, init];

    let _: () = msg_send![alert, setMessageText: NSString::alloc(nil).init_str("i3osx needs Accessibility permission")];
    let _: () = msg_send![alert, setInformativeText: NSString::alloc(nil).init_str("Enable this binary in System Settings → Privacy & Security → Accessibility, then launch i3osx again. This is required to enumerate and focus windows with native macOS Accessibility APIs.")];
    let _: () = msg_send![alert, setAlertStyle: 1_i64];
    let _: i64 = msg_send![alert, runModal];
}

pub(crate) type AXError = c_int;
pub(crate) type AXValueType = c_int;
pub(crate) type CFIndex = isize;
pub(crate) type CFArrayRef = *const c_void;
pub(crate) type CFBooleanRef = *const c_void;
pub(crate) type CFUUIDRef = *const c_void;
pub(crate) type AXUIElementRef = *const c_void;
pub(crate) type AXValueRef = *const c_void;
pub(crate) type AXObserverRef = *const c_void;
pub(crate) type CFRunLoopRef = *const c_void;
pub(crate) type CFRunLoopSourceRef = *const c_void;
pub(crate) type OSStatus = c_int;
pub(crate) type EventHandlerCallRef = *mut c_void;
pub(crate) type EventRef = *mut c_void;
pub(crate) type EventTargetRef = *mut c_void;
pub(crate) type EventHandlerRef = *mut c_void;
pub(crate) type EventHotKeyRef = *mut c_void;
pub(crate) type CGEventRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct EventTypeSpec {
    pub(crate) eventClass: u32,
    pub(crate) eventKind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct EventHotKeyID {
    pub(crate) signature: u32,
    pub(crate) id: u32,
}

pub(crate) const K_CFSTRING_ENCODING_UTF8: u32 = 0x0800_0100;
pub(crate) const K_EVENT_CLASS_KEYBOARD: u32 = 0x6b657962; // 'keyb'
pub(crate) const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
pub(crate) const K_EVENT_PARAM_DIRECT_OBJECT: u32 = 0x2d2d2d2d; // '----'
pub(crate) const TYPE_EVENT_HOTKEY_ID: u32 = 0x686b6964; // 'hkid'

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    pub(crate) fn GetApplicationEventTarget() -> EventTargetRef;
    pub(crate) fn InstallEventHandler(
        target: EventTargetRef,
        handler: unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> OSStatus,
        numTypes: u32,
        list: *mut EventTypeSpec,
        userData: *mut c_void,
        handlerRef: *mut EventHandlerRef,
    ) -> OSStatus;
    pub(crate) fn RegisterEventHotKey(
        inHotKeyCode: c_uint,
        inHotKeyModifiers: c_uint,
        inHotKeyID: EventHotKeyID,
        inTarget: EventTargetRef,
        inOptions: u32,
        outRef: *mut EventHotKeyRef,
    ) -> OSStatus;
    pub(crate) fn GetEventParameter(
        inEvent: EventRef,
        inName: u32,
        inDesiredType: u32,
        outActualType: *mut u32,
        inBufferSize: u32,
        outActualSize: *mut u32,
        outData: *mut c_void,
    ) -> OSStatus;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub(crate) static kCFBooleanTrue: CFBooleanRef;
    pub(crate) static kCFBooleanFalse: CFBooleanRef;
    pub(crate) static kCFRunLoopDefaultMode: CFStringRef;

    pub(crate) fn CFEqual(left: CFTypeRef, right: CFTypeRef) -> u8;
    pub(crate) fn CFRunLoopGetMain() -> CFRunLoopRef;
    pub(crate) fn CFRunLoopAddSource(
        rl: CFRunLoopRef,
        source: CFRunLoopSourceRef,
        mode: CFStringRef,
    );
    pub(crate) fn CFRunLoopRemoveSource(
        rl: CFRunLoopRef,
        source: CFRunLoopSourceRef,
        mode: CFStringRef,
    );
    pub(crate) fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        event_type: u32,
        position: CGPoint,
        button: u32,
    ) -> CGEventRef;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    pub(crate) fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;

    pub(crate) fn CGWindowListCopyWindowInfo(option: u32, relativeToWindow: u32) -> CFArrayRef;
    pub(crate) fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> CFUUIDRef;
    pub(crate) fn CFUUIDCreateString(allocator: *const c_void, uuid: CFUUIDRef) -> CFStringRef;

    pub(crate) fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    pub(crate) fn AXUIElementCreateApplication(pid: pid_t) -> AXUIElementRef;
    fn AXUIElementGetTypeID() -> usize;
    pub(crate) fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut pid_t) -> AXError;
    pub(crate) fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    pub(crate) fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    pub(crate) fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut u8,
    ) -> AXError;
    pub(crate) fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef)
    -> AXError;
    pub(crate) fn AXObserverCreate(
        application: pid_t,
        callback: unsafe extern "C" fn(AXObserverRef, AXUIElementRef, CFStringRef, *mut c_void),
        outObserver: *mut AXObserverRef,
    ) -> AXError;
    pub(crate) fn AXObserverAddNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
        refcon: *mut c_void,
    ) -> AXError;
    pub(crate) fn AXObserverGetRunLoopSource(observer: AXObserverRef) -> CFRunLoopSourceRef;
    pub(crate) fn _AXUIElementGetWindow(element: AXUIElementRef, out_window_id: *mut u32) -> i32;
    pub(crate) fn AXValueCreate(value_type: AXValueType, value: *const c_void) -> AXValueRef;
    pub(crate) fn AXValueGetValue(
        value: AXValueRef,
        value_type: AXValueType,
        out_value: *mut c_void,
    ) -> u8;

    pub(crate) fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    pub(crate) fn CFArrayGetValueAtIndex(array: CFArrayRef, index: CFIndex) -> *const c_void;
    pub(crate) fn CFBooleanGetValue(boolean: CFBooleanRef) -> u8;
    pub(crate) fn CFStringCreateWithCString(
        allocator: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    pub(crate) fn CFStringGetLength(string: CFStringRef) -> CFIndex;
    pub(crate) fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    pub(crate) fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
}

#[link(name = "SkyLight", kind = "framework")]
unsafe extern "C" {
    pub(crate) fn SLSMainConnectionID() -> c_int;
    pub(crate) fn SLSDisableUpdate(connection: c_int) -> c_int;
    pub(crate) fn SLSReenableUpdate(connection: c_int) -> c_int;
    pub(crate) fn SLSManagedDisplayGetCurrentSpace(
        connection: c_int,
        display_uuid: CFStringRef,
    ) -> u64;
    pub(crate) fn SLSCopyManagedDisplaySpaces(connection: c_int) -> CFArrayRef;
    pub(crate) fn SLSOrderWindow(
        connection: c_int,
        window_id: u32,
        mode: c_int,
        relative_to_window: u32,
    ) -> c_int;
}
