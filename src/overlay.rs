use crate::events::tab_click_target;
use crate::layout::{decorated_tab_title, split_tree_keys, split_tree_leaf_keys, split_tree_title};
use crate::model::{Frame, ManagedWindow, PendingSplit, SplitNode};
use crate::native::*;
use cocoa::base::{NO, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use libc::c_long;
use objc::{class, msg_send, sel, sel_impl};

const NS_TEXT_ALIGNMENT_LEFT: i64 = 0;
const NS_TEXT_ALIGNMENT_CENTER: i64 = 1;
const TAB_TITLE_LEFT_PADDING: f64 = 4.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TabStyle {
    Inactive,
    Active,
    FocusedInactive,
}

fn split_tab_style(focused: bool, active_master: bool) -> TabStyle {
    if active_master {
        TabStyle::FocusedInactive
    } else if focused {
        TabStyle::Active
    } else {
        TabStyle::Inactive
    }
}

pub(crate) struct TabOverlay {
    panel: id,
    content_view: id,
    guard_panel: id,
    guard_content_view: id,
}

impl TabOverlay {
    pub(crate) unsafe fn new() -> Self {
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
        let _: () = msg_send![panel, setLevel: NS_FLOATING_WINDOW_LEVEL + 1];
        let behavior = chrome_panel_collection_behavior();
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
        let _: () = msg_send![guard_panel, setLevel: NS_FLOATING_WINDOW_LEVEL + 2];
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
            panel,
            content_view,
            guard_panel,
            guard_content_view,
        }
    }

    pub(crate) unsafe fn update(
        &self,
        windows: &[ManagedWindow],
        focused: Option<&ManagedWindow>,
        outer: Frame,
        menu_bar_frame: Option<Frame>,
        split_root: Option<&SplitNode>,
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
        let split_keys = split_root.map(split_tree_keys);
        let split_leaf_keys = split_root.map(split_tree_leaf_keys).unwrap_or_default();
        let master_key = split_leaf_keys.first().cloned();
        let focused_in_split = split_keys
            .as_ref()
            .is_some_and(|keys| keys.contains(&focused.key()));
        let show_slave_bar = split_leaf_keys.len() > 1 && focused_in_split;
        let panel_height = if show_slave_bar {
            TAB_HEIGHT * 2.0
        } else {
            TAB_HEIGHT
        };

        let top_windows: Vec<ManagedWindow> = windows
            .iter()
            .filter(|window| {
                split_keys.as_ref().is_none_or(|keys| {
                    !keys.contains(&window.key()) || Some(window.key()) == master_key
                })
            })
            .cloned()
            .collect();
        let top_windows = if top_windows.is_empty() {
            windows.to_vec()
        } else {
            top_windows
        };
        let slave_windows: Vec<ManagedWindow> = split_leaf_keys
            .iter()
            .filter_map(|key| windows.iter().find(|window| window.key() == *key).cloned())
            .collect();
        let mut tab_outer = outer;
        if let Some(menu_bar_frame) = menu_bar_frame {
            tab_outer.y = tab_outer.y.max(menu_bar_frame.y + menu_bar_frame.height);
        }

        let frame = overlay_frame_for(tab_outer, panel_height);
        let _: () =
            msg_send![self.panel, setIgnoresMouseEvents: if suppress_input { YES } else { NO }];
        let _: () = msg_send![self.panel, setFrame: frame display: YES];
        let _: () = msg_send![self.content_view, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.size.width, panel_height))];

        let top_y = panel_height - TAB_HEIGHT;
        let top_tab_width = (frame.size.width / top_windows.len() as f64).max(1.0);
        for (index, window) in top_windows.iter().enumerate() {
            let is_master = Some(window.key()) == master_key;
            let style = split_tab_style(window.same_window(focused), focused_in_split && is_master);
            let rect = NSRect::new(
                NSPoint::new(index as f64 * top_tab_width, top_y),
                NSSize::new(top_tab_width, TAB_HEIGHT),
            );
            let title = if is_master && split_leaf_keys.len() > 1 {
                split_tree_title(split_root.unwrap(), windows)
            } else {
                decorated_tab_title(window, pending_split)
            };
            let tab = create_tab_button(&title, rect, style, window.manager_index);
            let _: () = msg_send![self.content_view, addSubview: tab];
            let _: () = msg_send![tab, release];

            let guard_rect = NSRect::new(
                NSPoint::new(index as f64 * top_tab_width, top_y),
                NSSize::new(top_tab_width, TAB_HEIGHT),
            );
            let guard = create_dead_zone_button(guard_rect, window.manager_index);
            let _: () = msg_send![self.guard_content_view, addSubview: guard];
            let _: () = msg_send![guard, release];
        }

        if show_slave_bar {
            let slave_tab_width = (frame.size.width / slave_windows.len() as f64).max(1.0);
            for (index, window) in slave_windows.iter().enumerate() {
                let style = split_tab_style(window.same_window(focused), false);
                let rect = NSRect::new(
                    NSPoint::new(index as f64 * slave_tab_width, 0.0),
                    NSSize::new(slave_tab_width, TAB_HEIGHT),
                );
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
        let _: () = msg_send![self.guard_panel, setFrame: guard_frame display: YES];
        let _: () = msg_send![self.guard_content_view, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.size.width, guard_height))];

        let _: () = msg_send![self.panel, displayIfNeeded];
        let _: () = msg_send![self.panel, orderFrontRegardless];
        if suppress_input || mouse_in_reveal_strip(frame) {
            let _: () = msg_send![self.guard_panel, orderOut: nil];
        } else {
            let _: () = msg_send![self.guard_panel, setLevel: NS_FLOATING_WINDOW_LEVEL + 2];
            let _: () = msg_send![self.guard_panel, displayIfNeeded];
            let _: () = msg_send![self.guard_panel, orderFrontRegardless];
        }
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
    let base_font: id = msg_send![class!(NSFont), fontWithName: font_name size: 11.0_f64];
    let _: () = msg_send![font_name, release];
    if base_font == nil {
        FONT = msg_send![class!(NSFont), monospacedSystemFontOfSize: 11.0 weight: 0.0];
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
    let configured: id = msg_send![class!(NSFont), fontWithDescriptor: descriptor size: 11.0_f64];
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
    );
}

pub(crate) unsafe fn set_centered_tab_title(button: id, title: &str, font: id, color: id) {
    set_attributed_tab_title(button, title, font, color, NS_TEXT_ALIGNMENT_CENTER, 0.0);
}

unsafe fn set_attributed_tab_title(
    button: id,
    title: &str,
    font: id,
    color: id,
    alignment: i64,
    left_padding: f64,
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
    ns_color(0.298, 0.471, 0.6, 1.0) // #4c7899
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

#[cfg(test)]
mod tab_style_tests {
    use super::*;

    #[test]
    fn focused_split_child_is_active_while_its_master_is_dim_active() {
        assert_eq!(split_tab_style(true, false), TabStyle::Active);
        assert_eq!(split_tab_style(false, true), TabStyle::FocusedInactive);
        assert_eq!(split_tab_style(true, true), TabStyle::FocusedInactive);
    }

    #[test]
    fn unrelated_tabs_remain_inactive() {
        assert_eq!(split_tab_style(false, false), TabStyle::Inactive);
    }
}
