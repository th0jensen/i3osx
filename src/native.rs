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
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};

use std::ptr;

pub(crate) const TAB_HEIGHT: f64 = 22.0;
pub(crate) const MENU_BAR_REVEAL_STRIP: f64 = 3.0;

pub(crate) struct AutoreleasePoolGuard(id);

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
pub(crate) const NS_FLOATING_WINDOW_LEVEL: i64 = 3;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: u64 = 1 << 0;
#[cfg(test)]
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE: u64 = 1 << 1;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT: u64 = 1 << 3;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: u64 = 1 << 4;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: u64 = 1 << 6;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: u64 = 1 << 8;
pub(crate) const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE: u64 = 1 << 9;
pub(crate) const NS_EVENT_MASK_LEFT_MOUSE_DOWN: u64 = 1 << 1;
pub(crate) const NS_EVENT_MASK_RIGHT_MOUSE_DOWN: u64 = 1 << 3;
pub(crate) const NS_EVENT_MASK_MOUSE_MOVED: u64 = 1 << 5;
pub(crate) const NS_EVENT_TYPE_MOUSE_MOVED: u64 = 5;

pub(crate) const K_AX_VALUE_CGPOINT_TYPE: AXValueType = 1;
pub(crate) const K_AX_VALUE_CGSIZE_TYPE: AXValueType = 2;

pub(crate) unsafe fn ax_elements_equal(left: AXUIElementRef, right: AXUIElementRef) -> bool {
    left == right
        || (!left.is_null()
            && !right.is_null()
            && CFEqual(left as CFTypeRef, right as CFTypeRef) != 0)
}

pub(crate) fn screensaver_panel_collection_behavior() -> u64 {
    NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
        | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
        | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
        | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY
}

pub(crate) fn chrome_panel_collection_behavior() -> u64 {
    NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
        | NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT
        | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
        | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_NONE
}

#[cfg(test)]
mod overlay_collection_behavior_tests {
    use super::*;

    #[test]
    fn tab_bar_and_spacebar_are_replicated_without_joining_fullscreen_spaces() {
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
    let primary_display_id = CGMainDisplayID();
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
            is_primary: display_id == primary_display_id,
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
            is_primary: true,
            frame,
            physical_frame: frame,
        });
    }

    result
}

pub(crate) unsafe fn display_space_indices(display_id: u32) -> Vec<(usize, bool)> {
    let uuid = CGDisplayCreateUUIDFromDisplayID(display_id);
    if uuid.is_null() {
        return Vec::new();
    }
    let uuid_string = CFUUIDCreateString(ptr::null(), uuid);
    let connection = SLSMainConnectionID();
    let current_space_id = SLSManagedDisplayGetCurrentSpace(connection, uuid_string);
    let managed_displays = SLSCopyManagedDisplaySpaces(connection);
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
    if !uuid_string.is_null() {
        CFRelease(uuid_string as CFTypeRef);
    }
    CFRelease(uuid);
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

pub(crate) fn frame_needs_update(current: Frame, target: Frame) -> bool {
    frame_delta(current, target) > 1.0
}

#[cfg(test)]
mod frame_update_tests {
    use super::*;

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
}

#[derive(Clone, Debug)]
pub(crate) struct CGWindowSnapshot {
    window_id: u32,
    owner_pid: pid_t,
    title: Option<String>,
    frame: Frame,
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
        if layer != 0 {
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

pub(crate) fn on_screen_window_id_for(
    snapshots: &[CGWindowSnapshot],
    pid: pid_t,
    frame: Frame,
    title: &str,
) -> Option<u32> {
    snapshots
        .iter()
        .filter(|snapshot| snapshot.owner_pid == pid)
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
            left.1
                .cmp(&right.1)
                .then_with(|| left.0.total_cmp(&right.0))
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
    pub(crate) fn rejects_same_pid_and_title_without_a_frame_match() {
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
        let off_space_frame = Frame {
            x: 1200.0,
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
    if previous.key.title == current.title {
        score -= 1_000.0;
    }
    if previous.key.window_id == current.window_id {
        score -= 10_000.0;
    }
    score
}

pub(crate) unsafe fn window_id_for_ax_window(pid: pid_t, frame: Frame, title: &str) -> Option<u32> {
    let snapshots = cg_window_snapshots();
    on_screen_window_id_for(&snapshots, pid, frame, title)
}

pub(crate) unsafe fn main_screen_height() -> f64 {
    let screens: id = msg_send![class!(NSScreen), screens];
    let count: usize = msg_send![screens, count];
    let mut max_y = 0.0_f64;

    for index in 0..count {
        let screen: id = msg_send![screens, objectAtIndex: index];
        let frame: NSRect = msg_send![screen, frame];
        max_y = max_y.max(frame.origin.y + frame.size.height);
    }

    max_y
}

pub(crate) unsafe fn discover_windows(
    config: &AppConfig,
    floating_windows: &HashSet<PersistentWindowKey>,
) -> Vec<ManagedWindow> {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let apps: id = msg_send![workspace, runningApplications];
    let count: usize = msg_send![apps, count];
    let current_pid = std::process::id() as pid_t;
    let cg_windows = cg_window_snapshots();
    let mut cg_match_counts = HashMap::new();
    let mut windows = Vec::new();

    for index in 0..count {
        let app: id = msg_send![apps, objectAtIndex: index];
        let pid: pid_t = msg_send![app, processIdentifier];
        let policy: c_long = msg_send![app, activationPolicy];

        if pid == current_pid || policy != 0 || crate::screensaver::owns_process(pid) {
            continue;
        }

        let bundle_id = app_bundle_id(app);
        if is_never_managed_application(bundle_id.as_deref()) {
            continue;
        }
        let app_display_name = app_name(app);

        let app_ax = AXUIElementCreateApplication(pid);
        if app_ax.is_null() {
            continue;
        }

        let mut value: CFTypeRef = ptr::null();
        if AXUIElementCopyAttributeValue(app_ax, ax_string("AXWindows"), &mut value) != 0
            || value.is_null()
        {
            CFRelease(app_ax as CFTypeRef);
            continue;
        }

        let window_count = CFArrayGetCount(value as CFArrayRef);
        let app_has_document_windows = (0..window_count).any(|window_index| {
            let element =
                CFArrayGetValueAtIndex(value as CFArrayRef, window_index) as AXUIElementRef;
            !element.is_null()
                && is_tilable_window(app, element)
                && ax_attribute_has_value(element, "AXDocument")
        });
        for window_index in 0..window_count {
            let element =
                CFArrayGetValueAtIndex(value as CFArrayRef, window_index) as AXUIElementRef;
            if element.is_null() || !is_tilable_window(app, element) {
                continue;
            }
            let candidate_has_document = ax_attribute_has_value(element, "AXDocument");
            if !should_manage_window_kind(app_has_document_windows, candidate_has_document) {
                continue;
            }

            let Some(frame) = ax_frame(element) else {
                continue;
            };

            if frame.width < 220.0 || frame.height < 140.0 {
                continue;
            }

            let raw_title = ax_string_value(element, "AXTitle")
                .filter(|title| !title.is_empty())
                .or_else(|| app_display_name.clone())
                .unwrap_or_else(|| "Untitled".to_string());
            if crate::screensaver::is_screensaver_title(&raw_title) {
                continue;
            }
            // AXWindows includes other Spaces; only manage windows present in the on-screen CG list.
            let Some(window_id) = on_screen_window_id_for(&cg_windows, pid, frame, &raw_title)
            else {
                continue;
            };
            *cg_match_counts.entry(window_id).or_insert(0_usize) += 1;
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
            if floating_windows.contains(&persistent_key) {
                continue;
            }
            match rule_action_for_window(
                config,
                bundle_id.as_deref(),
                app_display_name.as_deref(),
                &raw_title,
            ) {
                Some(RuleAction::Ignore) | Some(RuleAction::Floating) => continue,
                Some(RuleAction::Manage) | None => {}
            }

            CFRetain(element as CFTypeRef);
            windows.push(ManagedWindow {
                pid,
                bundle_id: bundle_id.clone(),
                window_id: Some(window_id),
                title,
                frame,
                element,
                manager_index: 0,
            });
        }

        CFRelease(value);
        CFRelease(app_ax as CFTypeRef);
    }

    // Public APIs do not expose an AX-to-Space identity. If multiple AX windows claim the same
    // visible CG window, omit them rather than moving an arbitrary off-Space element.
    windows.retain(|window| {
        window
            .window_id
            .and_then(|window_id| cg_match_counts.get(&window_id))
            == Some(&1)
    });

    windows.sort_by(|a, b| {
        if (a.frame.y - b.frame.y).abs() > 8.0 {
            a.frame.y.total_cmp(&b.frame.y)
        } else {
            a.frame.x.total_cmp(&b.frame.x)
        }
    });

    windows
}

pub(crate) unsafe fn frontmost_application_pid() -> Option<pid_t> {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let app: id = msg_send![workspace, frontmostApplication];
    (app != nil).then(|| msg_send![app, processIdentifier])
}

pub(crate) unsafe fn ax_window_with_title(pid: pid_t, title: &str) -> Option<AXUIElementRef> {
    let app = AXUIElementCreateApplication(pid);
    if app.is_null() {
        return None;
    }
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(app, ax_string("AXWindows"), &mut value) != 0
        || value.is_null()
    {
        CFRelease(app as CFTypeRef);
        return None;
    }

    let mut found = None;
    for index in 0..CFArrayGetCount(value as CFArrayRef) {
        let window = CFArrayGetValueAtIndex(value as CFArrayRef, index) as AXUIElementRef;
        if !window.is_null() && ax_string_value(window, "AXTitle").as_deref() == Some(title) {
            CFRetain(window as CFTypeRef);
            found = Some(window);
            break;
        }
    }
    CFRelease(value);
    CFRelease(app as CFTypeRef);
    found
}

pub(crate) unsafe fn ax_window_id(element: AXUIElementRef) -> Option<u32> {
    let mut wid: u32 = 0;
    if _AXUIElementGetWindow(element, &mut wid) == 0 && wid != 0 {
        Some(wid)
    } else {
        None
    }
}

pub(crate) unsafe fn ax_first_window_for_pid(pid: pid_t) -> Option<AXUIElementRef> {
    let app = AXUIElementCreateApplication(pid);
    if app.is_null() {
        return None;
    }
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(app, ax_string("AXWindows"), &mut value) != 0
        || value.is_null()
    {
        CFRelease(app as CFTypeRef);
        return None;
    }

    let mut found = None;
    let count = CFArrayGetCount(value as CFArrayRef);
    if count > 0 {
        let window = CFArrayGetValueAtIndex(value as CFArrayRef, 0) as AXUIElementRef;
        if !window.is_null() {
            CFRetain(window as CFTypeRef);
            found = Some(window);
        }
    }
    CFRelease(value);
    CFRelease(app as CFTypeRef);
    found
}

pub(crate) unsafe fn cg_window_id_with_title(pid: pid_t, title: &str) -> Option<u32> {
    cg_window_snapshots()
        .into_iter()
        .find(|window| window.owner_pid == pid && window.title.as_deref() == Some(title))
        .map(|window| window.window_id)
}

pub(crate) unsafe fn configure_screensaver_window(window_id: u32) {
    const K_CGS_MODAL_WINDOW_TAG_BIT: u32 = 1 << 31;
    const K_CGS_HIGH_QUALITY_RESAMPLING_TAG_BIT: u32 = 1 << 4;
    const K_CGS_IGNORE_FOR_EXPOSE_TAG_BIT: u32 = 1 << 7;
    const K_CGS_STICKY_TAG_BIT: u32 = 1 << 11;
    let mut tags = [
        K_CGS_STICKY_TAG_BIT
            | K_CGS_MODAL_WINDOW_TAG_BIT
            | K_CGS_HIGH_QUALITY_RESAMPLING_TAG_BIT
            | K_CGS_IGNORE_FOR_EXPOSE_TAG_BIT,
        0,
    ];
    let connection = SLSMainConnectionID();
    let _ = SLSSetWindowTags(connection, window_id, tags.as_mut_ptr(), 64);
    let _ = SLSSetWindowLevel(connection, window_id, CGWindowLevelForKey(13));
    let _ = SLSOrderWindow(connection, window_id, 1, window_id);
}

pub(crate) unsafe fn order_out_screensaver_window(window_id: u32) {
    let _ = SLSOrderWindow(SLSMainConnectionID(), window_id, -1, 0);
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

pub(crate) unsafe fn discover_frontmost_window() -> Option<ManagedWindow> {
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

    let mut value: CFTypeRef = ptr::null();
    let focused_result =
        AXUIElementCopyAttributeValue(app_ax, ax_string("AXFocusedWindow"), &mut value);
    if focused_result != 0 || value.is_null() {
        value = ptr::null();
        let _ = AXUIElementCopyAttributeValue(app_ax, ax_string("AXMainWindow"), &mut value);
    }
    CFRelease(app_ax as CFTypeRef);

    if value.is_null() {
        return None;
    }

    let element = value as AXUIElementRef;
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
        window_id: window_id_for_ax_window(pid, frame, &raw_title),
        title: normalize_window_title(
            &raw_title,
            bundle_id.as_deref(),
            app_display_name.as_deref(),
        ),
        frame,
        element,
        manager_index: 0,
    })
}

pub(crate) unsafe fn discover_focused_window() -> Option<ManagedWindow> {
    let system = AXUIElementCreateSystemWide();
    if system.is_null() {
        return None;
    }

    let mut value: CFTypeRef = ptr::null();
    let result = AXUIElementCopyAttributeValue(system, ax_string("AXFocusedWindow"), &mut value);
    CFRelease(system as CFTypeRef);

    if result != 0 || value.is_null() {
        return None;
    }

    let element = value as AXUIElementRef;
    let mut pid: pid_t = 0;
    let _ = AXUIElementGetPid(element, &mut pid);

    let frame = ax_frame(element).unwrap_or_default();
    let bundle_id = running_app_bundle_id(pid);
    let app_display_name = running_app_name(pid);
    let raw_title = ax_string_value(element, "AXTitle").unwrap_or_else(|| "Untitled".to_string());
    Some(ManagedWindow {
        pid,
        bundle_id: bundle_id.clone(),
        window_id: window_id_for_ax_window(pid, frame, &raw_title),
        title: normalize_window_title(
            &raw_title,
            bundle_id.as_deref(),
            app_display_name.as_deref(),
        ),
        frame,
        element,
        manager_index: 0,
    })
}

pub(crate) unsafe fn is_real_window(element: AXUIElementRef) -> bool {
    ax_string_value(element, "AXRole").as_deref() == Some("AXWindow")
}

fn should_manage_window_kind(app_has_document_windows: bool, candidate_has_document: bool) -> bool {
    !app_has_document_windows || candidate_has_document
}

pub(crate) unsafe fn is_tilable_window(_app: id, element: AXUIElementRef) -> bool {
    if !is_real_window(element) {
        return false;
    }

    if ax_bool(element, "AXMinimized").unwrap_or(false)
        || ax_bool(element, "AXFullScreen").unwrap_or(false)
        || ax_bool(element, "AXModal").unwrap_or(false)
    {
        return false;
    }

    let subrole = ax_string_value(element, "AXSubrole");
    if subrole.as_deref() != Some("AXStandardWindow") {
        return false;
    }

    ax_attribute_settable(element, "AXPosition") && ax_attribute_settable(element, "AXSize")
}

pub(crate) fn is_never_managed_application(bundle_id: Option<&str>) -> bool {
    bundle_id == Some("com.apple.Terminal")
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
    fn terminal_is_excluded_before_window_discovery() {
        assert!(is_never_managed_application(Some("com.apple.Terminal")));
        assert!(!is_never_managed_application(Some("com.mitchellh.ghostty")));
        assert!(!is_never_managed_application(None));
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
}

pub(crate) unsafe fn ax_attribute_settable(element: AXUIElementRef, attribute: &str) -> bool {
    let mut settable: u8 = 0;
    AXUIElementIsAttributeSettable(element, ax_string(attribute), &mut settable) == 0
        && settable != 0
}

pub(crate) unsafe fn set_ax_frame(element: AXUIElementRef, frame: Frame) -> bool {
    let position = CGPoint {
        x: frame.x,
        y: frame.y,
    };
    let size = CGSize {
        width: frame.width,
        height: frame.height,
    };

    let position_value = AXValueCreate(
        K_AX_VALUE_CGPOINT_TYPE,
        &position as *const _ as *const c_void,
    );
    let size_value = AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, &size as *const _ as *const c_void);

    if position_value.is_null() || size_value.is_null() {
        if !position_value.is_null() {
            CFRelease(position_value as CFTypeRef);
        }
        if !size_value.is_null() {
            CFRelease(size_value as CFTypeRef);
        }
        return false;
    }

    let position_result = AXUIElementSetAttributeValue(
        element,
        ax_string("AXPosition"),
        position_value as CFTypeRef,
    );
    let size_result =
        AXUIElementSetAttributeValue(element, ax_string("AXSize"), size_value as CFTypeRef);

    CFRelease(position_value as CFTypeRef);
    CFRelease(size_value as CFTypeRef);

    position_result == 0 && size_result == 0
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

pub(crate) unsafe fn running_app_bundle_id(pid: pid_t) -> Option<String> {
    let app: id =
        msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
    if app == nil { None } else { app_bundle_id(app) }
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
pub(crate) type CGEventTapProxy = *mut c_void;
pub(crate) type CGEventRef = *mut c_void;
pub(crate) type CFMachPortRef = *mut c_void;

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
pub(crate) const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
pub(crate) const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
pub(crate) const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
pub(crate) const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
pub(crate) const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
pub(crate) const K_CG_EVENT_KEY_DOWN: u32 = 10;
pub(crate) const K_CG_EVENT_KEY_UP: u32 = 11;
pub(crate) const K_CG_EVENT_FLAGS_CHANGED: u32 = 12;
pub(crate) const K_CG_EVENT_SYSTEM_DEFINED: u32 = 14;
pub(crate) const K_CG_EVENT_SCROLL_WHEEL: u32 = 22;
pub(crate) const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
pub(crate) const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
pub(crate) const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xffff_fffe;
pub(crate) const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xffff_ffff;
pub(crate) const K_CG_EVENT_SOURCE_UNIX_PROCESS_ID: u32 = 41;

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
    pub(crate) static kCFRunLoopDefaultMode: CFStringRef;
    pub(crate) static kCFRunLoopCommonModes: CFStringRef;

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
    pub(crate) fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: CFMachPortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
    pub(crate) fn CFMachPortInvalidate(port: CFMachPortRef);

    pub(crate) fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: unsafe extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    pub(crate) fn CGEventTapEnable(tap: CFMachPortRef, enable: u8);
    pub(crate) fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    pub(crate) fn CGPreflightListenEventAccess() -> u8;
    pub(crate) fn CGRequestListenEventAccess() -> u8;
    pub(crate) fn CGDisplayHideCursor(display: u32) -> c_int;
    pub(crate) fn CGDisplayShowCursor(display: u32) -> c_int;
    pub(crate) fn CGWindowLevelForKey(key: c_int) -> c_int;

    pub(crate) fn CGWindowListCopyWindowInfo(option: u32, relativeToWindow: u32) -> CFArrayRef;
    pub(crate) fn CGMainDisplayID() -> u32;
    pub(crate) fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> CFUUIDRef;
    pub(crate) fn CFUUIDCreateString(allocator: *const c_void, uuid: CFUUIDRef) -> CFStringRef;

    pub(crate) fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    pub(crate) fn AXUIElementCreateApplication(pid: pid_t) -> AXUIElementRef;
    pub(crate) fn AXUIElementCreateSystemWide() -> AXUIElementRef;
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
    pub(crate) fn SLSManagedDisplayGetCurrentSpace(
        connection: c_int,
        display_uuid: CFStringRef,
    ) -> u64;
    pub(crate) fn SLSCopyManagedDisplaySpaces(connection: c_int) -> CFArrayRef;
    pub(crate) fn SLSSetWindowTags(
        connection: c_int,
        window_id: u32,
        tags: *mut u32,
        tag_size: c_int,
    ) -> c_int;
    pub(crate) fn SLSSetWindowLevel(connection: c_int, window_id: u32, level: c_int) -> c_int;
    pub(crate) fn SLSOrderWindow(
        connection: c_int,
        window_id: u32,
        mode: c_int,
        relative_to_window: u32,
    ) -> c_int;
}
