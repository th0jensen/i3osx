use crate::events::tab_click_target;
use crate::layout::{
    active_split_tab_rows, decorated_tab_title, split_forest_keys, split_root_containing,
    split_tree_leaf_fractions, split_tree_leaf_keys, split_tree_title,
};
use crate::model::{Frame, ManagedWindow, PendingSplit, SplitNode, WindowKey};
use crate::native::*;
use cocoa::base::{NO, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use libc::c_long;
use objc::{class, msg_send, sel, sel_impl};
use std::collections::HashSet;

const NS_TEXT_ALIGNMENT_LEFT: i64 = 0;
const NS_TEXT_ALIGNMENT_CENTER: i64 = 1;
const TAB_TITLE_LEFT_PADDING: f64 = 4.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TabStyle {
    Inactive,
    Active,
    FocusedInactive,
}

fn visible_split_representative(
    root: &SplitNode,
    visible_keys: &HashSet<WindowKey>,
) -> Option<WindowKey> {
    split_tree_leaf_keys(root)
        .into_iter()
        .find(|key| visible_keys.contains(key))
}

fn split_tab_style(focused: bool, active_master: bool, native_focus: bool) -> TabStyle {
    if !native_focus {
        TabStyle::Inactive
    } else if active_master {
        TabStyle::FocusedInactive
    } else if focused {
        TabStyle::Active
    } else {
        TabStyle::Inactive
    }
}

pub(crate) struct TabOverlay {
    display_id: u32,
    space_id: u64,
    panel: id,
    content_view: id,
    guard_panel: id,
    guard_content_view: id,
}

impl TabOverlay {
    pub(crate) unsafe fn new(display_id: u32, space_id: u64) -> Self {
        let panel: id = msg_send![class!(NSPanel), alloc];
        let panel: id = msg_send![
            panel,
            initWithContentRect: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, TAB_HEIGHT))
            styleMask: NS_WINDOW_STYLE_MASK_BORDERLESS | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
            backing: NS_BACKING_STORE_BUFFERED
            defer: NO
        ];

        let clear: id = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![panel, setOpaque: NO];
        let _: () = msg_send![panel, setHasShadow: NO];
        let _: () = msg_send![panel, setBackgroundColor: clear];
        let _: () = msg_send![panel, setIgnoresMouseEvents: NO];
        let _: () = msg_send![panel, setHidesOnDeactivate: NO];
        let _: () = msg_send![panel, setReleasedWhenClosed: NO];
        let _: () = msg_send![panel, setLevel: NS_I3_TAB_WINDOW_LEVEL];
        let behavior = tab_panel_collection_behavior();
        let _: () = msg_send![panel, setCollectionBehavior: behavior];

        let content_view: id = msg_send![class!(NSView), alloc];
        let content_view: id = msg_send![
            content_view,
            initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, TAB_HEIGHT))
        ];
        let _: () = msg_send![content_view, setWantsLayer: YES];
        let content_layer: id = msg_send![content_view, layer];
        let content_color: id = msg_send![i3_unfocused_background(), CGColor];
        let _: () = msg_send![content_layer, setBackgroundColor: content_color];
        let _: () = msg_send![panel, setContentView: content_view];

        let guard_panel: id = msg_send![class!(NSPanel), alloc];
        let guard_panel: id = msg_send![
            guard_panel,
            initWithContentRect: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0))
            styleMask: NS_WINDOW_STYLE_MASK_BORDERLESS | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
            backing: NS_BACKING_STORE_BUFFERED
            defer: NO
        ];
        let _: () = msg_send![guard_panel, setOpaque: NO];
        let _: () = msg_send![guard_panel, setHasShadow: NO];
        let _: () = msg_send![guard_panel, setBackgroundColor: clear];
        let _: () = msg_send![guard_panel, setIgnoresMouseEvents: NO];
        let _: () = msg_send![guard_panel, setHidesOnDeactivate: NO];
        let _: () = msg_send![guard_panel, setReleasedWhenClosed: NO];
        let _: () = msg_send![guard_panel, setLevel: NS_I3_GUARD_WINDOW_LEVEL];
        let _: () = msg_send![guard_panel, setCollectionBehavior: behavior];

        let guard_content_view: id = msg_send![class!(NSView), alloc];
        let guard_content_view: id = msg_send![
            guard_content_view,
            initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0))
        ];
        let _: () = msg_send![guard_content_view, setWantsLayer: YES];
        let guard_layer: id = msg_send![guard_content_view, layer];
        let guard_color: id = msg_send![clear, CGColor];
        let _: () = msg_send![guard_layer, setBackgroundColor: guard_color];
        let _: () = msg_send![guard_panel, setContentView: guard_content_view];

        Self {
            display_id,
            space_id,
            panel,
            content_view,
            guard_panel,
            guard_content_view,
        }
    }

    pub(crate) fn belongs_to(&self, display_id: u32, space_id: u64) -> bool {
        self.display_id == display_id && self.space_id == space_id
    }

    pub(crate) fn display_id(&self) -> u32 {
        self.display_id
    }

    pub(crate) fn identity(&self) -> (u32, u64) {
        (self.display_id, self.space_id)
    }

    pub(crate) unsafe fn update(
        &self,
        windows: &[ManagedWindow],
        focused: Option<&ManagedWindow>,
        native_focus: bool,
        outer: Frame,
        menu_bar_frame: Option<Frame>,
        split_roots: &[SplitNode],
        pending_split: Option<&PendingSplit>,
    ) {
        let _: () = msg_send![self.panel, setAlphaValue: 1.0_f64];
        let Some(focused) = focused else {
            let _: () = msg_send![self.panel, orderOut: nil];
            return;
        };

        if windows.is_empty() {
            let _: () = msg_send![self.panel, orderOut: nil];
            return;
        }

        self.clear_tabs();

        let suppress_input = menu_bar_frame.is_some();
        let split_keys = split_forest_keys(split_roots);
        let visible_keys: HashSet<WindowKey> = windows.iter().map(ManagedWindow::key).collect();
        let active_root = split_root_containing(split_roots, &focused.key());
        let split_leaf_keys = active_root.map(split_tree_leaf_keys).unwrap_or_default();
        let active_master_key =
            active_root.and_then(|root| visible_split_representative(root, &visible_keys));
        let show_slave_bar = active_root.is_some_and(|root| active_split_tab_rows(root, true) == 2);
        let panel_height = if show_slave_bar {
            TAB_HEIGHT * 2.0
        } else {
            TAB_HEIGHT
        };

        let top_windows: Vec<ManagedWindow> = windows
            .iter()
            .filter(|window| {
                let key = window.key();
                !split_keys.contains(&key)
                    || split_root_containing(split_roots, &key)
                        .and_then(|root| visible_split_representative(root, &visible_keys))
                        == Some(key)
            })
            .cloned()
            .collect();
        let top_windows = if top_windows.is_empty() {
            windows.to_vec()
        } else {
            top_windows
        };
        let slave_windows: Vec<(usize, ManagedWindow)> = split_leaf_keys
            .iter()
            .enumerate()
            .filter_map(|(index, key)| {
                windows
                    .iter()
                    .find(|window| window.key() == *key)
                    .cloned()
                    .map(|window| (index, window))
            })
            .collect();
        let mut tab_outer = outer;
        if let Some(menu_bar_frame) = menu_bar_frame {
            tab_outer.y = tab_outer.y.max(menu_bar_frame.y + menu_bar_frame.height);
        }

        let frame = overlay_frame_for(tab_outer, panel_height);
        let _: () =
            msg_send![self.panel, setIgnoresMouseEvents: if suppress_input { YES } else { NO }];
        let _: () = msg_send![self.panel, setFrame: frame display: NO];
        let _: () = msg_send![self.content_view, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.size.width, panel_height))];

        let top_y = panel_height - TAB_HEIGHT;
        let top_fractions = vec![1.0; top_windows.len()];
        let top_spans = tab_spans(frame.size.width, &top_fractions);
        for (index, window) in top_windows.iter().enumerate() {
            let window_key = window.key();
            let window_root = split_root_containing(split_roots, &window_key);
            let is_master = window_root
                .and_then(|root| visible_split_representative(root, &visible_keys))
                == Some(window_key);
            let active_master = Some(window.key()) == active_master_key;
            let style = split_tab_style(window.same_window(focused), active_master, native_focus);
            let (x, width) = top_spans[index];
            let rect = NSRect::new(NSPoint::new(x, top_y), NSSize::new(width, TAB_HEIGHT));
            let title = if is_master {
                split_tree_title(window_root.unwrap(), windows)
            } else {
                decorated_tab_title(window, pending_split)
            };
            let tab = create_tab_button(&title, rect, style, window.manager_index);
            let _: () = msg_send![self.content_view, addSubview: tab];
            let _: () = msg_send![tab, release];

            let guard = create_dead_zone_button(rect, window.manager_index);
            let _: () = msg_send![self.guard_content_view, addSubview: guard];
            let _: () = msg_send![guard, release];
        }

        if show_slave_bar {
            let fractions = split_tree_leaf_fractions(active_root.unwrap());
            let slave_spans = tab_spans(frame.size.width, &fractions);
            for (leaf_index, window) in &slave_windows {
                let (x, width) = slave_spans[*leaf_index];
                let style = split_tab_style(window.same_window(focused), false, native_focus);
                let rect = NSRect::new(NSPoint::new(x, 0.0), NSSize::new(width, TAB_HEIGHT));
                let title = decorated_tab_title(window, pending_split);
                let tab = create_tab_button(&title, rect, style, window.manager_index);
                let _: () = msg_send![self.content_view, addSubview: tab];
                let _: () = msg_send![tab, release];
                let guard = create_dead_zone_button(rect, window.manager_index);
                let _: () = msg_send![self.guard_content_view, addSubview: guard];
                let _: () = msg_send![guard, release];
            }
        }

        let guard_height = (panel_height - MENU_BAR_REVEAL_STRIP).max(1.0);
        let guard_frame = NSRect::new(frame.origin, NSSize::new(frame.size.width, guard_height));
        let _: () = msg_send![self.guard_panel, setFrame: guard_frame display: NO];
        let _: () = msg_send![self.guard_content_view, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.size.width, guard_height))];

        let _: () = msg_send![self.panel, displayIfNeeded];
        let _: () = msg_send![self.panel, orderFrontRegardless];
        if suppress_input || mouse_in_reveal_strip(frame) {
            let _: () = msg_send![self.guard_panel, orderOut: nil];
        } else {
            let _: () = msg_send![self.guard_panel, setLevel: NS_I3_GUARD_WINDOW_LEVEL];
            let _: () = msg_send![self.guard_panel, displayIfNeeded];
            let _: () = msg_send![self.guard_panel, orderFrontRegardless];
        }
    }

    pub(crate) unsafe fn update_split_preview(&self, fractions: &[f64]) {
        let frame: NSRect = msg_send![self.content_view, frame];
        update_slave_tab_frames(self.content_view, frame.size.width, fractions);
        update_slave_tab_frames(self.guard_content_view, frame.size.width, fractions);
    }

    pub(crate) unsafe fn suspend_input(&self) {
        let _: () = msg_send![self.panel, setIgnoresMouseEvents: YES];
        let _: () = msg_send![self.guard_panel, orderOut: nil];
    }

    pub(crate) unsafe fn hide_tabs(&self) {
        let _: () = msg_send![self.panel, orderOut: nil];
        let _: () = msg_send![self.guard_panel, orderOut: nil];
    }

    pub(crate) unsafe fn hide(&self) {
        self.hide_tabs();
    }

    pub(crate) unsafe fn clear_tabs(&self) {
        clear_subviews(self.content_view);
        clear_subviews(self.guard_content_view);
    }
}

impl Drop for TabOverlay {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.panel, orderOut: nil];
            let _: () = msg_send![self.guard_panel, orderOut: nil];
            let _: () = msg_send![self.panel, release];
            let _: () = msg_send![self.content_view, release];
            let _: () = msg_send![self.guard_panel, release];
            let _: () = msg_send![self.guard_content_view, release];
        }
    }
}

unsafe fn update_slave_tab_frames(view: id, width: f64, fractions: &[f64]) {
    let subviews: id = msg_send![view, subviews];
    let count: usize = msg_send![subviews, count];
    let mut slave_tabs = Vec::with_capacity(fractions.len());
    for index in 0..count {
        let subview: id = msg_send![subviews, objectAtIndex: index];
        let frame: NSRect = msg_send![subview, frame];
        if frame.origin.y.abs() <= 0.5 {
            slave_tabs.push(subview);
        }
    }
    if slave_tabs.len() != fractions.len() {
        return;
    }

    for (subview, (x, tab_width)) in slave_tabs.into_iter().zip(tab_spans(width, fractions)) {
        let frame = NSRect::new(NSPoint::new(x, 0.0), NSSize::new(tab_width, TAB_HEIGHT));
        let _: () = msg_send![subview, setFrame: frame];
    }
}

pub(crate) unsafe fn clear_subviews(view: id) {
    let subviews: id = msg_send![view, subviews];
    let copy: id = msg_send![subviews, copy];
    let count: usize = msg_send![copy, count];

    for index in 0..count {
        let subview: id = msg_send![copy, objectAtIndex: index];
        let _: () = msg_send![subview, removeFromSuperview];
    }

    let _: () = msg_send![copy, release];
}

pub(crate) unsafe fn create_dead_zone_button(rect: NSRect, index: usize) -> id {
    let button: id = msg_send![class!(NSButton), alloc];
    let button: id = msg_send![button, initWithFrame: rect];
    let title = NSString::alloc(nil).init_str("");
    let _: () = msg_send![button, setTitle: title];
    let _: () = msg_send![title, release];
    let _: () = msg_send![button, setTag: index as c_long];
    let _: () = msg_send![button, setTarget: tab_click_target()];
    let _: () = msg_send![button, setAction: sel!(tabClicked:)];
    let _: () = msg_send![button, setBordered: NO];
    let _: () = msg_send![button, setBezelStyle: 0_i64];
    let _: () = msg_send![button, setButtonType: 0_u64];
    let _: () = msg_send![button, setTransparent: YES];
    button
}

pub(crate) unsafe fn create_tab_button(
    title: &str,
    rect: NSRect,
    style: TabStyle,
    index: usize,
) -> id {
    let button: id = msg_send![class!(NSButton), alloc];
    let button: id = msg_send![button, initWithFrame: rect];

    let _: () = msg_send![button, setTag: index as c_long];
    let _: () = msg_send![button, setTarget: tab_click_target()];
    let _: () = msg_send![button, setAction: sel!(tabClicked:)];
    let _: () = msg_send![button, setBordered: NO];
    let _: () = msg_send![button, setBezelStyle: 0_i64];
    let _: () = msg_send![button, setButtonType: 0_u64];
    let _: () = msg_send![button, setWantsLayer: YES];

    let font = tab_title_font();
    let _: () = msg_send![button, setFont: font];
    let _: () = msg_send![button, setAlignment: NS_TEXT_ALIGNMENT_LEFT];
    let cell: id = msg_send![button, cell];
    let _: () = msg_send![cell, setAlignment: NS_TEXT_ALIGNMENT_LEFT];
    let _: () = msg_send![cell, setWraps: NO];
    let _: () = msg_send![cell, setUsesSingleLineMode: YES];

    let (background, border, text) = match style {
        TabStyle::Active => (
            i3_focused_background(),
            i3_focused_border(),
            i3_focused_text(),
        ),
        TabStyle::FocusedInactive => (
            i3_focused_inactive_background(),
            i3_focused_inactive_border(),
            i3_focused_text(),
        ),
        TabStyle::Inactive => (
            i3_unfocused_background(),
            i3_unfocused_border(),
            i3_unfocused_text(),
        ),
    };

    set_left_aligned_tab_title(button, title, font, text);
    let _: () = msg_send![button, setContentTintColor: text];
    let layer: id = msg_send![button, layer];
    let background_color: id = msg_send![background, CGColor];
    let border_color: id = msg_send![border, CGColor];
    let _: () = msg_send![layer, setBackgroundColor: background_color];
    let _: () = msg_send![layer, setBorderWidth: 1.0_f64];
    let _: () = msg_send![layer, setBorderColor: border_color];

    button
}

pub(crate) unsafe fn tab_title_font() -> id {
    static mut FONT: id = nil;
    if FONT != nil {
        return FONT;
    }

    let font_name = NSString::alloc(nil).init_str("JetBrainsMonoNF-Regular");
    let base_font: id = msg_send![class!(NSFont), fontWithName: font_name size: 12.0_f64];
    let _: () = msg_send![font_name, release];
    if base_font == nil {
        FONT = msg_send![class!(NSFont), monospacedSystemFontOfSize: 12.0 weight: 0.0];
        let _: id = msg_send![FONT, retain];
        return FONT;
    }

    let type_key = NSString::alloc(nil).init_str("CTFeatureTypeIdentifier");
    let selector_key = NSString::alloc(nil).init_str("CTFeatureSelectorIdentifier");
    let feature_settings: id = msg_send![class!(NSMutableArray), alloc];
    let feature_settings: id = msg_send![feature_settings, init];
    for (feature_type, selector) in [(1_i64, 3_i64), (36_i64, 1_i64)] {
        let setting: id = msg_send![class!(NSMutableDictionary), alloc];
        let setting: id = msg_send![setting, init];
        let feature_type: id = msg_send![class!(NSNumber), numberWithInteger: feature_type];
        let selector: id = msg_send![class!(NSNumber), numberWithInteger: selector];
        let _: () = msg_send![setting, setObject: feature_type forKey: type_key];
        let _: () = msg_send![setting, setObject: selector forKey: selector_key];
        let _: () = msg_send![feature_settings, addObject: setting];
        let _: () = msg_send![setting, release];
    }
    let _: () = msg_send![type_key, release];
    let _: () = msg_send![selector_key, release];

    let settings_key = NSString::alloc(nil).init_str("NSCTFontFeatureSettingsAttribute");
    let attributes: id = msg_send![class!(NSMutableDictionary), alloc];
    let attributes: id = msg_send![attributes, init];
    let _: () = msg_send![attributes, setObject: feature_settings forKey: settings_key];
    let descriptor: id = msg_send![base_font, fontDescriptor];
    let descriptor: id = msg_send![descriptor, fontDescriptorByAddingAttributes: attributes];
    let configured: id = msg_send![class!(NSFont), fontWithDescriptor: descriptor size: 12.0_f64];
    let _: () = msg_send![settings_key, release];
    let _: () = msg_send![attributes, release];
    let _: () = msg_send![feature_settings, release];

    FONT = if configured == nil {
        base_font
    } else {
        configured
    };
    let _: id = msg_send![FONT, retain];
    FONT
}

unsafe fn set_left_aligned_tab_title(button: id, title: &str, font: id, color: id) {
    set_attributed_tab_title(
        button,
        title,
        font,
        color,
        NS_TEXT_ALIGNMENT_LEFT,
        TAB_TITLE_LEFT_PADDING,
        0.0,
    );
}

pub(crate) unsafe fn set_centered_tab_title_with_baseline(
    button: id,
    title: &str,
    font: id,
    color: id,
    baseline_offset: f64,
) {
    set_attributed_tab_title(
        button,
        title,
        font,
        color,
        NS_TEXT_ALIGNMENT_CENTER,
        0.0,
        baseline_offset,
    );
}

unsafe fn set_attributed_tab_title(
    button: id,
    title: &str,
    font: id,
    color: id,
    alignment: i64,
    left_padding: f64,
    baseline_offset: f64,
) {
    let paragraph: id = msg_send![class!(NSMutableParagraphStyle), alloc];
    let paragraph: id = msg_send![paragraph, init];
    let _: () = msg_send![paragraph, setAlignment: alignment];
    let _: () = msg_send![paragraph, setFirstLineHeadIndent: left_padding];
    let _: () = msg_send![paragraph, setHeadIndent: left_padding];
    let _: () = msg_send![paragraph, setLineBreakMode: 4_i64];

    let attributes: id = msg_send![class!(NSMutableDictionary), alloc];
    let attributes: id = msg_send![attributes, init];
    for (key, value) in [
        ("NSFont", font),
        ("NSColor", color),
        ("NSParagraphStyle", paragraph),
    ] {
        let key = NSString::alloc(nil).init_str(key);
        let _: () = msg_send![attributes, setObject: value forKey: key];
        let _: () = msg_send![key, release];
    }
    let baseline_key = NSString::alloc(nil).init_str("NSBaselineOffset");
    let baseline: id = msg_send![class!(NSNumber), numberWithDouble: baseline_offset];
    let _: () = msg_send![attributes, setObject: baseline forKey: baseline_key];
    let _: () = msg_send![baseline_key, release];

    let ligature_key = NSString::alloc(nil).init_str("NSLigature");
    let ligatures_off: id = msg_send![class!(NSNumber), numberWithInteger: 0_i64];
    let _: () = msg_send![attributes, setObject: ligatures_off forKey: ligature_key];
    let _: () = msg_send![ligature_key, release];

    let title = NSString::alloc(nil).init_str(title);
    let attributed: id = msg_send![class!(NSAttributedString), alloc];
    let attributed: id = msg_send![attributed, initWithString: title attributes: attributes];
    let _: () = msg_send![button, setAttributedTitle: attributed];
    let _: () = msg_send![attributed, release];
    let _: () = msg_send![title, release];
    let _: () = msg_send![attributes, release];
    let _: () = msg_send![paragraph, release];
}

pub(crate) unsafe fn ns_color(r: f64, g: f64, b: f64, a: f64) -> id {
    msg_send![class!(NSColor), colorWithCalibratedRed: r green: g blue: b alpha: a]
}

pub(crate) unsafe fn i3_focused_border() -> id {
    let (red, green, blue) = active_border_rgb();
    ns_color(red, green, blue, 1.0) // #4c7899
}

pub(crate) unsafe fn i3_focused_background() -> id {
    ns_color(0.157, 0.333, 0.467, 1.0) // #285577
}

pub(crate) unsafe fn i3_focused_text() -> id {
    ns_color(1.0, 1.0, 1.0, 1.0) // #ffffff
}

pub(crate) unsafe fn i3_focused_inactive_background() -> id {
    ns_color(0.373, 0.404, 0.416, 1.0) // #5f676a, i3 client.focused_inactive
}

pub(crate) unsafe fn i3_focused_inactive_border() -> id {
    ns_color(0.2, 0.2, 0.2, 1.0) // #333333
}

pub(crate) unsafe fn i3_unfocused_background() -> id {
    ns_color(0.133, 0.133, 0.133, 1.0) // #222222
}

pub(crate) unsafe fn i3_unfocused_text() -> id {
    ns_color(0.533, 0.533, 0.533, 1.0) // #888888
}

pub(crate) unsafe fn i3_unfocused_border() -> id {
    ns_color(0.2, 0.2, 0.2, 1.0) // #333333, subtle but visible like i3 inactive tab borders
}

fn tab_spans(width: f64, fractions: &[f64]) -> Vec<(f64, f64)> {
    if fractions.is_empty() {
        return Vec::new();
    }
    let valid: Vec<f64> = fractions
        .iter()
        .map(|fraction| {
            if fraction.is_finite() && *fraction > 0.0 {
                *fraction
            } else {
                1.0
            }
        })
        .collect();
    let total: f64 = valid.iter().sum();
    let mut cumulative = 0.0;
    let mut start = 0.0;
    valid
        .iter()
        .enumerate()
        .map(|(index, fraction)| {
            cumulative += fraction;
            let end = if index + 1 == valid.len() {
                width
            } else {
                (width * cumulative / total).round()
            };
            let span = (start, (end - start).max(1.0));
            start = end;
            span
        })
        .collect()
}

pub(crate) fn active_border_rgb() -> (f64, f64, f64) {
    (76.0 / 255.0, 120.0 / 255.0, 153.0 / 255.0)
}

#[cfg(test)]
mod tab_style_tests {
    use super::*;

    fn key(id: u32) -> WindowKey {
        WindowKey {
            pid: id as libc::pid_t,
            bundle_id: Some(format!("app.{id}")),
            window_id: Some(id),
            title: format!("Window {id}"),
        }
    }

    #[test]
    fn first_visible_split_leaf_represents_a_temporarily_missing_master() {
        let root = SplitNode::Split {
            orientation: crate::model::SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 1.0],
        };

        assert_eq!(
            visible_split_representative(&root, &HashSet::from([key(2)])),
            Some(key(2))
        );
    }

    #[test]
    fn focused_split_child_is_active_while_its_master_is_dim_active() {
        assert_eq!(split_tab_style(true, false, true), TabStyle::Active);
        assert_eq!(
            split_tab_style(false, true, true),
            TabStyle::FocusedInactive
        );
        assert_eq!(split_tab_style(true, true, true), TabStyle::FocusedInactive);
    }

    #[test]
    fn unrelated_tabs_remain_inactive() {
        assert_eq!(split_tab_style(false, false, true), TabStyle::Inactive);
    }

    #[test]
    fn remembered_tiled_selection_is_inactive_when_its_settings_client_has_focus() {
        assert_eq!(split_tab_style(true, false, false), TabStyle::Inactive);
        assert_eq!(split_tab_style(true, true, false), TabStyle::Inactive);
        assert_eq!(split_tab_style(false, true, false), TabStyle::Inactive);
        // Returning native focus restores styling without losing selection.
        assert_eq!(split_tab_style(true, false, true), TabStyle::Active);
    }

    #[test]
    fn active_border_uses_the_uniform_i3_focused_color() {
        assert_eq!(
            active_border_rgb(),
            (76.0 / 255.0, 120.0 / 255.0, 153.0 / 255.0)
        );
    }

    #[test]
    fn tab_spans_share_exact_boundaries_and_fill_the_row() {
        assert_eq!(
            tab_spans(1000.0, &[0.333, 0.667]),
            vec![(0.0, 333.0), (333.0, 667.0)]
        );
        assert_eq!(
            tab_spans(101.0, &[1.0, 1.0]),
            vec![(0.0, 51.0), (51.0, 50.0)]
        );
    }
}
