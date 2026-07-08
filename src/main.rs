#![allow(non_snake_case, deprecated, unexpected_cfgs, unsafe_op_in_unsafe_fn)]

use block::ConcreteBlock;
use cocoa::appkit::{NSApplication, NSApplicationActivationPolicyAccessory};
use cocoa::base::{BOOL, NO, YES, id, nil};
use cocoa::foundation::{NSAutoreleasePool, NSPoint, NSRect, NSSize, NSString};
use core_foundation::base::{CFRelease, CFRetain, CFTypeRef};
use core_foundation::string::CFStringRef;
use libc::{c_char, c_double, c_int, c_long, c_uint, c_void, pid_t};
use objc::declare::ClassDecl;
use objc::runtime::{Object, Sel};
use objc::{class, msg_send, sel, sel_impl};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::{CStr, CString};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::Command;
use std::ptr;

const TAB_HEIGHT: f64 = 22.0;
const MENU_BAR_REVEAL_STRIP: f64 = 3.0;
const MENU_BAR_FALLBACK_HEIGHT: f64 = 30.0;

const LEFT_KEY_CODE: u16 = 123;
const RIGHT_KEY_CODE: u16 = 124;
const RETURN_KEY_CODE: u16 = 36;
const F_KEY_CODE: u16 = 3;
const H_KEY_CODE: u16 = 4;
const T_KEY_CODE: u16 = 17;
const V_KEY_CODE: u16 = 9;

const CARBON_SHIFT_KEY: u32 = 1 << 9;
const CARBON_CONTROL_KEY: u32 = 1 << 12;
const CARBON_OPTION_KEY: u32 = 1 << 11;
const CARBON_COMMAND_KEY: u32 = 1 << 8;
const CARBON_HYPER_MASK: u32 = CARBON_CONTROL_KEY | CARBON_OPTION_KEY | CARBON_COMMAND_KEY;
const CARBON_HYPER_SHIFT_MASK: u32 = CARBON_HYPER_MASK | CARBON_SHIFT_KEY;
const HOTKEY_SIGNATURE: u32 = 0x69336f73; // 'i3os'
const HOTKEY_FOCUS_LEFT: u32 = 1;
const HOTKEY_FOCUS_RIGHT: u32 = 2;
const HOTKEY_SHIFT_FOCUS_LEFT: u32 = 3;
const HOTKEY_SHIFT_FOCUS_RIGHT: u32 = 4;
const HOTKEY_TOGGLE_GHOSTTY: u32 = 5;
const HOTKEY_TOGGLE_FLOATING: u32 = 6;
const HOTKEY_SPLIT_VERTICAL: u32 = 7;
const HOTKEY_SPLIT_HORIZONTAL: u32 = 8;
const HOTKEY_SPLIT_TOGGLE: u32 = 9;
const HOTKEY_SPLIT_OFF: u32 = 10;
const GHOSTTY_TOGGLE_SCRIPT: &str = "/Users/thomas/scripts/toggle-ghostty.sh";

#[derive(Clone, Debug, Deserialize, Serialize)]
struct AppConfig {
    #[serde(default)]
    general: GeneralConfig,
    #[serde(default)]
    rules: Vec<WindowRule>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct GeneralConfig {
    #[serde(default = "default_ghostty_toggle_script")]
    ghostty_toggle_script: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct WindowRule {
    action: RuleAction,
    bundle_id: Option<String>,
    app_name: Option<String>,
    title_contains: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum RuleAction {
    Manage,
    Ignore,
    Floating,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PersistentState {
    #[serde(default)]
    floating: Vec<PersistentWindowKey>,
    #[serde(default)]
    tab_order: Vec<PersistentWindowKey>,
    #[serde(default)]
    split_roots: Vec<Option<PersistentSplitNode>>,
}

#[derive(Clone, Debug, Eq, Deserialize, Serialize)]
struct PersistentWindowKey {
    bundle_id: Option<String>,
    #[serde(default)]
    window_id: Option<u32>,
    title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
enum PersistentSplitNode {
    Leaf(PersistentWindowKey),
    Split {
        orientation: SplitOrientation,
        children: Vec<PersistentSplitNode>,
    },
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            rules: default_rules(),
        }
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            ghostty_toggle_script: default_ghostty_toggle_script(),
        }
    }
}

fn default_ghostty_toggle_script() -> String {
    GHOSTTY_TOGGLE_SCRIPT.to_string()
}

fn default_rules() -> Vec<WindowRule> {
    vec![
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.finder".to_string()),
            app_name: None,
            title_contains: None,
        },
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.systempreferences".to_string()),
            app_name: None,
            title_contains: None,
        },
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.systemsettings".to_string()),
            app_name: None,
            title_contains: None,
        },
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.notificationcenter".to_string()),
            app_name: None,
            title_contains: None,
        },
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.dock".to_string()),
            app_name: None,
            title_contains: None,
        },
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.controlcenter".to_string()),
            app_name: None,
            title_contains: None,
        },
    ]
}

fn app_support_dir() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Library/Application Support/i3osx")
}

fn config_path() -> PathBuf {
    app_support_dir().join("config.toml")
}

fn state_path() -> PathBuf {
    app_support_dir().join("state.json")
}

fn ensure_app_files() {
    let dir = app_support_dir();
    if let Err(error) = fs::create_dir_all(&dir) {
        eprintln!("i3osx: failed to create {}: {}", dir.display(), error);
        return;
    }

    let config = config_path();
    if !config.exists() {
        let default = toml::to_string_pretty(&AppConfig::default()).unwrap_or_default();
        if let Err(error) = fs::write(&config, default) {
            eprintln!(
                "i3osx: failed to write default config {}: {}",
                config.display(),
                error
            );
        }
    }
}

fn load_config() -> AppConfig {
    ensure_app_files();
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(contents) => match toml::from_str(&contents) {
            Ok(config) => config,
            Err(error) => {
                eprintln!(
                    "i3osx: failed to parse config {}: {}; using defaults",
                    path.display(),
                    error
                );
                AppConfig::default()
            }
        },
        Err(error) => {
            eprintln!(
                "i3osx: failed to read config {}: {}; using defaults",
                path.display(),
                error
            );
            AppConfig::default()
        }
    }
}

fn load_state() -> PersistentState {
    ensure_app_files();
    let path = state_path();
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => PersistentState::default(),
    }
}

fn save_state(state: &PersistentState) {
    ensure_app_files();
    let path = state_path();
    match serde_json::to_string_pretty(state) {
        Ok(contents) => {
            if let Err(error) = fs::write(&path, contents) {
                eprintln!("i3osx: failed to write state {}: {}", path.display(), error);
            }
        }
        Err(error) => eprintln!("i3osx: failed to serialize state: {}", error),
    }
}

const NS_WINDOW_STYLE_MASK_BORDERLESS: u64 = 0;
const NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL: u64 = 1 << 7;
const NS_BACKING_STORE_BUFFERED: u64 = 2;
const NS_FLOATING_WINDOW_LEVEL: i64 = 3;
const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: u64 = 1 << 0;
const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: u64 = 1 << 4;
const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: u64 = 1 << 6;
const NS_EVENT_MASK_LEFT_MOUSE_DOWN: u64 = 1 << 1;
const NS_EVENT_MASK_RIGHT_MOUSE_DOWN: u64 = 1 << 3;
const NS_EVENT_MASK_KEY_DOWN: u64 = 1 << 10;

const K_AX_VALUE_CGPOINT_TYPE: AXValueType = 1;
const K_AX_VALUE_CGSIZE_TYPE: AXValueType = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: c_double,
    y: c_double,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    width: c_double,
    height: c_double,
}

#[derive(Clone, Copy, Debug, Default)]
struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Clone, Debug, Eq)]
struct WindowKey {
    pid: pid_t,
    bundle_id: Option<String>,
    window_id: Option<u32>,
    title: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum SplitOrientation {
    Vertical,
    Horizontal,
}

impl SplitOrientation {
    fn toggled(self) -> Self {
        match self {
            Self::Vertical => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
        }
    }
}

#[derive(Clone, Debug)]
enum SplitNode {
    Leaf(WindowKey),
    Split {
        orientation: SplitOrientation,
        children: Vec<SplitNode>,
    },
}

#[derive(Clone, Debug)]
struct PendingSplit {
    anchor: WindowKey,
    orientation: SplitOrientation,
}

struct ManagedWindow {
    pid: pid_t,
    bundle_id: Option<String>,
    window_id: Option<u32>,
    title: String,
    frame: Frame,
    element: AXUIElementRef,
    manager_index: usize,
}

impl Clone for ManagedWindow {
    fn clone(&self) -> Self {
        unsafe {
            CFRetain(self.element as CFTypeRef);
        }

        Self {
            pid: self.pid,
            bundle_id: self.bundle_id.clone(),
            window_id: self.window_id,
            title: self.title.clone(),
            frame: self.frame,
            element: self.element,
            manager_index: self.manager_index,
        }
    }
}

impl Drop for ManagedWindow {
    fn drop(&mut self) {
        unsafe {
            CFRelease(self.element as CFTypeRef);
        }
    }
}

impl PartialEq for PersistentWindowKey {
    fn eq(&self, other: &Self) -> bool {
        match (self.window_id, other.window_id) {
            (Some(left), Some(right)) => left == right && self.bundle_id == other.bundle_id,
            (None, None) => self.title == other.title && self.bundle_id == other.bundle_id,
            _ => false,
        }
    }
}

impl Hash for PersistentWindowKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bundle_id.hash(state);
        if let Some(window_id) = self.window_id {
            window_id.hash(state);
        } else {
            self.title.hash(state);
        }
    }
}

impl PartialEq for WindowKey {
    fn eq(&self, other: &Self) -> bool {
        if self.pid != other.pid {
            return false;
        }

        match (self.window_id, other.window_id) {
            (Some(left), Some(right)) => left == right,
            (None, None) => self.title == other.title && self.bundle_id == other.bundle_id,
            _ => false,
        }
    }
}

impl Hash for WindowKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pid.hash(state);
        if let Some(window_id) = self.window_id {
            window_id.hash(state);
        } else {
            self.bundle_id.hash(state);
            self.title.hash(state);
        }
    }
}

impl PersistentWindowKey {
    fn matches_runtime(&self, key: &WindowKey) -> bool {
        match (self.window_id, key.window_id) {
            (Some(persisted), Some(runtime)) => {
                persisted == runtime && self.bundle_id == key.bundle_id
            }
            _ => self.title == key.title && self.bundle_id == key.bundle_id,
        }
    }
}

impl WindowKey {
    fn persistent(&self) -> PersistentWindowKey {
        PersistentWindowKey {
            bundle_id: self.bundle_id.clone(),
            window_id: self.window_id,
            title: self.title.clone(),
        }
    }
}

impl ManagedWindow {
    fn matches(&self, other: &ManagedWindow) -> bool {
        self.same_window(other)
            || (self.pid == other.pid
                && (self.frame.x - other.frame.x).abs() < 10.0
                && (self.frame.y - other.frame.y).abs() < 10.0
                && (self.frame.width - other.frame.width).abs() < 10.0
                && (self.frame.height - other.frame.height).abs() < 10.0)
    }

    fn same_window(&self, other: &ManagedWindow) -> bool {
        if self.pid != other.pid {
            return false;
        }

        match (self.window_id, other.window_id) {
            (Some(left), Some(right)) => left == right,
            _ => self.element == other.element || self.title == other.title,
        }
    }

    fn key(&self) -> WindowKey {
        WindowKey {
            pid: self.pid,
            bundle_id: self.bundle_id.clone(),
            window_id: self.window_id,
            title: self.title.clone(),
        }
    }
}

struct TabOverlay {
    panel: id,
    content_view: id,
    guard_panel: id,
    guard_content_view: id,
}

impl TabOverlay {
    unsafe fn new() -> Self {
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
        let behavior = NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
            | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
            | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE;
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

    unsafe fn update(
        &self,
        windows: &[ManagedWindow],
        focused: Option<&ManagedWindow>,
        outer: Frame,
        screen: ScreenInfo,
        split_root: Option<&SplitNode>,
        pending_split: Option<&PendingSplit>,
    ) {
        let Some(focused) = focused else {
            let _: () = msg_send![self.panel, orderOut: nil];
            return;
        };

        if windows.is_empty() {
            let _: () = msg_send![self.panel, orderOut: nil];
            return;
        }

        self.clear_tabs();

        let pointer_in_reveal_zone = mouse_in_physical_menu_reveal_zone(screen);
        let menu_bar_frame = active_menu_bar_frame_for_screen(screen);
        let suppress_input = menu_bar_frame.is_some() || pointer_in_reveal_zone;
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
        } else if suppress_input {
            tab_outer.y = tab_outer
                .y
                .max(screen.physical_frame.y + MENU_BAR_FALLBACK_HEIGHT);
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
            let selected = if focused_in_split && is_master {
                true
            } else {
                window.same_window(focused) || window.matches(focused)
            };
            let rect = NSRect::new(
                NSPoint::new(index as f64 * top_tab_width, top_y),
                NSSize::new(top_tab_width, TAB_HEIGHT),
            );
            let title = decorated_tab_title(
                window,
                pending_split,
                is_master && split_leaf_keys.len() > 1,
            );
            let tab = create_tab_button(&title, rect, selected, window.manager_index);
            let _: () = msg_send![self.content_view, addSubview: tab];

            let guard_rect = NSRect::new(
                NSPoint::new(index as f64 * top_tab_width, top_y),
                NSSize::new(top_tab_width, TAB_HEIGHT),
            );
            let guard = create_dead_zone_button(guard_rect, window.manager_index);
            let _: () = msg_send![self.guard_content_view, addSubview: guard];
        }

        if show_slave_bar {
            let slave_tab_width = (frame.size.width / slave_windows.len() as f64).max(1.0);
            for (index, window) in slave_windows.iter().enumerate() {
                let selected = window.same_window(focused) || window.matches(focused);
                let rect = NSRect::new(
                    NSPoint::new(index as f64 * slave_tab_width, 0.0),
                    NSSize::new(slave_tab_width, TAB_HEIGHT),
                );
                let title = decorated_tab_title(window, pending_split, false);
                let tab = create_tab_button(&title, rect, selected, window.manager_index);
                let _: () = msg_send![self.content_view, addSubview: tab];
                let guard = create_dead_zone_button(rect, window.manager_index);
                let _: () = msg_send![self.guard_content_view, addSubview: guard];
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
        eprintln!(
            "i3osx: tab bar shown at x={} y={} w={} h={} with {} top tabs",
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
            top_windows.len()
        );
    }

    unsafe fn hide(&self) {
        let _: () = msg_send![self.panel, orderOut: nil];
        let _: () = msg_send![self.guard_panel, orderOut: nil];
    }

    unsafe fn clear_tabs(&self) {
        clear_subviews(self.content_view);
        clear_subviews(self.guard_content_view);
    }
}

#[derive(Clone, Copy)]
struct ScreenInfo {
    frame: Frame,
    physical_frame: Frame,
}

#[derive(Clone, Debug)]
struct ChromeIdentity {
    key: WindowKey,
    frame: Frame,
}

struct WindowManager {
    overlays: Vec<TabOverlay>,
    windows: Vec<ManagedWindow>,
    focused: Option<ManagedWindow>,
    config: AppConfig,
    floating_windows: HashSet<PersistentWindowKey>,
    tab_order: Vec<WindowKey>,
    persisted_tab_order: Vec<PersistentWindowKey>,
    split_roots: Vec<Option<SplitNode>>,
    persisted_split_roots: Vec<Option<PersistentSplitNode>>,
    chrome_identities: Vec<ChromeIdentity>,
    pending_split: Option<PendingSplit>,
    last_split_orientation: SplitOrientation,
    observed_pids: HashSet<pid_t>,
    ax_observers: Vec<AXObserverRef>,
    paused: bool,
}

impl WindowManager {
    unsafe fn new() -> Self {
        let config = load_config();
        let state = load_state();
        Self {
            overlays: Vec::new(),
            windows: Vec::new(),
            focused: None,
            config,
            floating_windows: state.floating.into_iter().collect(),
            tab_order: Vec::new(),
            persisted_tab_order: state.tab_order,
            split_roots: Vec::new(),
            persisted_split_roots: state.split_roots,
            chrome_identities: Vec::new(),
            pending_split: None,
            last_split_orientation: SplitOrientation::Vertical,
            observed_pids: HashSet::new(),
            ax_observers: Vec::new(),
            paused: false,
        }
    }

    unsafe fn refresh(&mut self) {
        if self.paused {
            for overlay in &self.overlays {
                overlay.hide();
            }
            return;
        }

        let previous_focus = self.focused.clone();
        self.windows = discover_windows(&self.config, &self.floating_windows);
        self.stabilize_chrome_identities();
        self.ensure_ax_observers();
        self.reconcile_tab_order();
        for (index, window) in self.windows.iter_mut().enumerate() {
            window.manager_index = index;
        }
        let screens = screen_infos();
        self.ensure_overlay_count(screens.len());
        self.ensure_split_root_count(screens.len());
        let ax_focus = discover_focused_window().or_else(|| discover_frontmost_window());

        self.focused = if let Some(focused) = &ax_focus {
            self.windows
                .iter()
                .find(|window| window.same_window(focused) || window.matches(focused))
                .cloned()
                .or_else(|| {
                    self.windows
                        .iter()
                        .find(|window| window.pid == focused.pid)
                        .cloned()
                })
        } else if let Some(focused) = &previous_focus {
            self.windows
                .iter()
                .find(|window| window.same_window(focused) || window.matches(focused))
                .cloned()
        } else {
            None
        };

        if self.focused.is_none() {
            self.focused = self.windows.first().cloned();
        }

        let groups = build_screen_groups(&screens, &self.windows);
        self.consume_pending_split(&screens, &groups);
        self.reconcile_split_roots();
        self.apply_layout(&screens, &groups);
        self.update_overlays(&screens, &groups);
        self.remember_chrome_identities();
    }

    fn stabilize_chrome_identities(&mut self) {
        if self.chrome_identities.is_empty() {
            return;
        }

        let previous_counts = chrome_identity_counts(&self.chrome_identities);
        let current_counts = managed_window_counts(&self.windows);
        let mut used_previous = HashSet::new();
        let mut replacements = Vec::new();

        for window in &self.windows {
            let current_key = window.key();
            if let Some(index) = self
                .chrome_identities
                .iter()
                .position(|identity| identity.key == current_key)
            {
                used_previous.insert(index);
                continue;
            }

            let Some((previous_index, previous)) = self
                .chrome_identities
                .iter()
                .enumerate()
                .filter(|(index, _)| !used_previous.contains(index))
                .filter(|(_, identity)| {
                    let bucket = chrome_bucket(identity.key.pid, identity.key.bundle_id.as_ref());
                    previous_counts.get(&bucket) == current_counts.get(&bucket)
                })
                .filter(|(_, identity)| same_chrome_candidate(identity, window))
                .min_by(|(_, left), (_, right)| {
                    chrome_match_score(left, window).total_cmp(&chrome_match_score(right, window))
                })
            else {
                continue;
            };

            replacements.push((previous.key.clone(), current_key, window.title.clone()));
            used_previous.insert(previous_index);
        }

        for (previous_key, current_key, title) in replacements {
            eprintln!(
                "i3osx: remapped preserved tab identity for '{}' despite title/window-id churn",
                title
            );
            self.replace_window_key_in_state(&previous_key, &current_key);
        }
    }

    fn replace_window_key_in_state(&mut self, previous: &WindowKey, current: &WindowKey) {
        for key in &mut self.tab_order {
            if key == previous {
                *key = current.clone();
            }
        }

        for root in &mut self.split_roots {
            if let Some(root) = root {
                replace_key_in_split_node(root, previous, current);
            }
        }

        if let Some(pending) = &mut self.pending_split {
            if pending.anchor == *previous {
                pending.anchor = current.clone();
            }
        }

        let previous_persistent = previous.persistent();
        let current_persistent = current.persistent();

        for key in &mut self.persisted_tab_order {
            if *key == previous_persistent {
                *key = current_persistent.clone();
            }
        }

        for root in &mut self.persisted_split_roots {
            if let Some(root) = root {
                replace_key_in_persistent_split_node(
                    root,
                    &previous_persistent,
                    &current_persistent,
                );
            }
        }

        if self.floating_windows.remove(&previous_persistent) {
            self.floating_windows.insert(current_persistent);
        }
    }

    fn remember_chrome_identities(&mut self) {
        self.chrome_identities = self
            .windows
            .iter()
            .map(|window| ChromeIdentity {
                key: window.key(),
                frame: window.frame,
            })
            .collect();
    }

    unsafe fn ensure_ax_observers(&mut self) {
        let pids: Vec<pid_t> = self.windows.iter().map(|window| window.pid).collect();
        for pid in pids {
            if self.observed_pids.contains(&pid) {
                continue;
            }

            let app = AXUIElementCreateApplication(pid);
            if app.is_null() {
                continue;
            }

            let mut observer: AXObserverRef = ptr::null();
            if AXObserverCreate(pid, ax_observer_callback, &mut observer) == 0
                && !observer.is_null()
            {
                let _ = AXObserverAddNotification(
                    observer,
                    app,
                    ax_string("AXFocusedWindowChanged"),
                    ptr::null_mut(),
                );
                let _ = AXObserverAddNotification(
                    observer,
                    app,
                    ax_string("AXMainWindowChanged"),
                    ptr::null_mut(),
                );
                let _ = AXObserverAddNotification(
                    observer,
                    app,
                    ax_string("AXWindowCreated"),
                    ptr::null_mut(),
                );
                let _ = AXObserverAddNotification(
                    observer,
                    app,
                    ax_string("AXUIElementDestroyed"),
                    ptr::null_mut(),
                );

                let source = AXObserverGetRunLoopSource(observer);
                if !source.is_null() {
                    CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopDefaultMode);
                }

                self.ax_observers.push(observer);
                self.observed_pids.insert(pid);
            }

            CFRelease(app as CFTypeRef);
        }
    }

    fn persist_state(&mut self) {
        let state = PersistentState {
            floating: self.floating_windows.iter().cloned().collect(),
            tab_order: self.tab_order.iter().map(|key| key.persistent()).collect(),
            split_roots: self
                .split_roots
                .iter()
                .map(|root| root.as_ref().map(persistent_split_node))
                .collect(),
        };
        self.persisted_tab_order = state.tab_order.clone();
        self.persisted_split_roots = state.split_roots.clone();
        save_state(&state);
    }

    fn reload_config(&mut self) {
        self.config = load_config();
        eprintln!("i3osx: reloaded config from {}", config_path().display());
    }

    unsafe fn stop_management(&mut self) {
        self.paused = true;
        for overlay in &self.overlays {
            overlay.hide();
        }
        eprintln!("i3osx: stopped window management");
    }

    fn reconcile_tab_order(&mut self) {
        let current_keys: HashSet<WindowKey> =
            self.windows.iter().map(|window| window.key()).collect();

        if self.tab_order.is_empty() && !self.persisted_tab_order.is_empty() {
            self.tab_order = self
                .persisted_tab_order
                .iter()
                .filter_map(|persisted| {
                    self.windows
                        .iter()
                        .find(|window| persisted.matches_runtime(&window.key()))
                        .map(|window| window.key())
                })
                .collect();
        }

        self.tab_order.retain(|key| current_keys.contains(key));

        for window in &self.windows {
            let key = window.key();
            if !self.tab_order.contains(&key) {
                self.tab_order.push(key);
            }
        }

        self.tab_order.sort_by_key(|key| {
            self.persisted_tab_order
                .iter()
                .position(|persisted| persisted.matches_runtime(key))
                .unwrap_or(usize::MAX)
        });

        self.windows.sort_by_key(|window| {
            self.tab_order
                .iter()
                .position(|key| *key == window.key())
                .unwrap_or(usize::MAX)
        });
    }

    fn ensure_split_root_count(&mut self, count: usize) {
        if self.split_roots.is_empty() && !self.persisted_split_roots.is_empty() {
            self.split_roots = self
                .persisted_split_roots
                .iter()
                .map(|root| {
                    root.as_ref()
                        .and_then(|root| runtime_split_node(root, &self.windows))
                })
                .collect();
        }

        while self.split_roots.len() < count {
            self.split_roots.push(None);
        }

        if count == 0 {
            self.split_roots.clear();
            return;
        }

        if self.split_roots.len() > count {
            let extras: Vec<Option<SplitNode>> = self.split_roots.drain(count..).collect();
            let target = self
                .focused
                .as_ref()
                .and_then(|focused| {
                    self.windows
                        .iter()
                        .find(|window| window.same_window(focused))
                })
                .and_then(|window| unsafe { screen_index_for_frame(&screen_infos(), window.frame) })
                .unwrap_or(0)
                .min(count - 1);
            let mut merged = false;

            for extra in extras.into_iter().flatten() {
                self.split_roots[target] =
                    merge_split_roots(self.split_roots[target].take(), extra);
                merged = true;
            }

            if merged {
                self.persist_state();
            }
        }
    }

    unsafe fn ensure_overlay_count(&mut self, count: usize) {
        while self.overlays.len() < count {
            self.overlays.push(TabOverlay::new());
        }

        for overlay in self.overlays.iter().skip(count) {
            overlay.hide();
        }
    }

    unsafe fn apply_layout(&mut self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        if self.focused.is_none() {
            return;
        }

        for (screen_index, group) in groups.iter().enumerate() {
            if group.is_empty() {
                continue;
            }

            let outer = screens[screen_index].frame;
            let root = self
                .split_roots
                .get(screen_index)
                .and_then(|root| root.as_ref());
            let root_keys = root.map(split_tree_keys).unwrap_or_default();
            let root_active = self
                .focused
                .as_ref()
                .is_some_and(|focused| root_keys.contains(&focused.key()));
            let reserved_tabs = if root_active && root_keys.len() > 1 {
                2.0
            } else {
                1.0
            };
            let content = Frame {
                x: outer.x,
                y: outer.y + TAB_HEIGHT * reserved_tabs,
                width: outer.width,
                height: (outer.height - TAB_HEIGHT * reserved_tabs).max(80.0),
            };

            if let Some(root) = root {
                let mut placements = Vec::new();
                layout_split_node(root, content, &mut placements);
                for (key, frame) in &placements {
                    if let Some(window) =
                        self.windows.iter_mut().find(|window| window.key() == *key)
                    {
                        if set_ax_frame(window.element, *frame) {
                            window.frame = *frame;
                        }
                    }
                }

                if root_active {
                    raise_split_windows(&mut self.windows, &root_keys, self.focused.as_ref());
                } else {
                    if let Some(focused) = self.focused.as_ref() {
                        if let Some(window) = self.windows.iter_mut().find(|window| {
                            window.same_window(focused) && !root_keys.contains(&window.key())
                        }) {
                            if set_ax_frame(window.element, content) {
                                window.frame = content;
                            }
                        }
                    }
                }
            } else {
                for &window_index in group {
                    let window = &mut self.windows[window_index];
                    if set_ax_frame(window.element, content) {
                        window.frame = content;
                    }
                }
            }

            if let Some(focused) = &mut self.focused {
                if group
                    .iter()
                    .any(|&index| self.windows[index].same_window(focused))
                {
                    focused.frame = outer;
                }
            }
        }
    }

    unsafe fn update_overlays(&self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        for (screen_index, overlay) in self.overlays.iter().enumerate() {
            let Some(group) = groups.get(screen_index) else {
                overlay.hide();
                continue;
            };

            if group.is_empty() {
                overlay.hide();
                continue;
            }

            let split_root = self
                .split_roots
                .get(screen_index)
                .and_then(|root| root.as_ref());
            let windows: Vec<ManagedWindow> = group
                .iter()
                .map(|&index| self.windows[index].clone())
                .collect();
            if windows.is_empty() {
                overlay.hide();
                continue;
            }
            let focused = self
                .focused
                .as_ref()
                .and_then(|focused| windows.iter().find(|window| window.same_window(focused)))
                .or_else(|| windows.first());

            overlay.update(
                &windows,
                focused,
                screens[screen_index].frame,
                screens[screen_index],
                split_root,
                self.pending_split.as_ref(),
            );
        }
    }

    unsafe fn focus_left(&mut self) {
        self.focus_offset(-1);
    }

    unsafe fn focus_right(&mut self) {
        self.focus_offset(1);
    }

    unsafe fn move_left(&mut self) {
        self.move_offset(-1);
    }

    unsafe fn move_right(&mut self) {
        self.move_offset(1);
    }

    unsafe fn set_split_mode(&mut self, orientation: SplitOrientation) {
        let Some(anchor) = self.focused.as_ref().map(|window| window.key()) else {
            return;
        };
        self.pending_split = Some(PendingSplit {
            anchor,
            orientation,
        });
        self.last_split_orientation = orientation;
        eprintln!("i3osx: pending {:?} split", orientation);
    }

    unsafe fn toggle_split_mode(&mut self) {
        self.set_split_mode(self.last_split_orientation.toggled());
    }

    unsafe fn turn_off_tab_mode(&mut self) {
        self.refresh();
        let Some(focused) = self.focused.as_ref() else {
            return;
        };
        let screens = screen_infos();
        let Some(focused_index) = self
            .windows
            .iter()
            .position(|window| window.same_window(focused))
        else {
            return;
        };
        let screen_index =
            screen_index_for_frame(&screens, self.windows[focused_index].frame).unwrap_or(0);
        if let Some(root) = self.split_roots.get_mut(screen_index) {
            *root = None;
        }
        self.pending_split = None;
        self.persist_state();
        self.refresh();
        eprintln!("i3osx: released tab/split tree on current monitor");
    }

    unsafe fn consume_pending_split(&mut self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        let Some(pending) = self.pending_split.clone() else {
            return;
        };
        let Some(focused) = self.focused.as_ref() else {
            return;
        };
        let focused_key = focused.key();

        let Some(focused_index) = self
            .windows
            .iter()
            .position(|window| window.key() == focused_key)
        else {
            return;
        };
        let screen_index =
            screen_index_for_frame(screens, self.windows[focused_index].frame).unwrap_or(0);
        let Some(group) = groups.get(screen_index) else {
            return;
        };

        let mut anchor_key = pending.anchor.clone();
        if !group
            .iter()
            .any(|&index| self.windows[index].key() == anchor_key)
        {
            let Some(resolved_anchor) = self.resolve_window_key_in_group(&anchor_key, group) else {
                eprintln!(
                    "i3osx: pending split anchor disappeared before insertion; cancelling split"
                );
                self.pending_split = None;
                return;
            };
            eprintln!("i3osx: resolved pending split anchor after window-id/title churn");
            self.replace_window_key_in_state(&anchor_key, &resolved_anchor);
            anchor_key = resolved_anchor;
        }

        if focused_key == anchor_key {
            return;
        }

        let root = self.split_roots[screen_index]
            .take()
            .unwrap_or_else(|| SplitNode::Leaf(anchor_key.clone()));
        let root = remove_key_from_split_tree(root, &focused_key)
            .unwrap_or(SplitNode::Leaf(anchor_key.clone()));
        self.split_roots[screen_index] = Some(insert_split_relative(
            root,
            &anchor_key,
            focused_key,
            pending.orientation,
        ));
        self.pending_split = None;
        self.persist_state();
        eprintln!(
            "i3osx: inserted focused window into {:?} split",
            pending.orientation
        );
    }

    fn resolve_window_key_in_group(&self, key: &WindowKey, group: &[usize]) -> Option<WindowKey> {
        if let Some(window) = group
            .iter()
            .filter_map(|&index| self.windows.get(index))
            .find(|window| window.key() == *key)
        {
            return Some(window.key());
        }

        let identity = self
            .chrome_identities
            .iter()
            .find(|identity| identity.key == *key)?;
        let previous_counts = chrome_identity_counts(&self.chrome_identities);
        let current_counts = managed_window_counts(&self.windows);
        let bucket = chrome_bucket(identity.key.pid, identity.key.bundle_id.as_ref());
        if previous_counts.get(&bucket) != current_counts.get(&bucket) {
            return None;
        }

        group
            .iter()
            .filter_map(|&index| self.windows.get(index))
            .filter(|window| same_chrome_candidate(identity, window))
            .min_by(|left, right| {
                chrome_match_score(identity, left).total_cmp(&chrome_match_score(identity, right))
            })
            .map(|window| window.key())
    }

    fn reconcile_split_roots(&mut self) {
        let current_keys: HashSet<WindowKey> =
            self.windows.iter().map(|window| window.key()).collect();
        for root in &mut self.split_roots {
            if let Some(existing) = root.take() {
                *root = prune_split_tree(existing, &current_keys);
            }
        }
    }

    unsafe fn toggle_floating(&mut self) {
        let target = discover_focused_window().or_else(|| discover_frontmost_window());
        let Some(window) = target else {
            eprintln!("i3osx: no focused window to toggle floating");
            return;
        };

        let key = window.key().persistent();
        if self.floating_windows.remove(&key) {
            eprintln!("i3osx: disabled floating for '{}'", window.title);
        } else {
            let floating_frame = reasonable_floating_frame(window.frame);
            if set_ax_frame(window.element, floating_frame) {
                eprintln!(
                    "i3osx: enabled floating for '{}' at x={} y={} w={} h={}",
                    window.title,
                    floating_frame.x,
                    floating_frame.y,
                    floating_frame.width,
                    floating_frame.height
                );
            } else {
                eprintln!("i3osx: enabled floating for '{}'", window.title);
            }
            self.floating_windows.insert(key);
        }

        self.persist_state();
        self.refresh();
    }

    fn execute_ghostty_toggle(&self) {
        let script = &self.config.general.ghostty_toggle_script;
        match Command::new(script).spawn() {
            Ok(_) => eprintln!("i3osx: executed {}", script),
            Err(error) => eprintln!("i3osx: failed to execute {}: {}", script, error),
        }
    }

    unsafe fn move_offset(&mut self, offset: isize) {
        self.refresh();
        if self.windows.is_empty() {
            return;
        }

        let screens = screen_infos();
        let groups = build_screen_groups(&screens, &self.windows);
        let Some(focused_index) = self.focused.as_ref().and_then(|focused| {
            self.windows
                .iter()
                .position(|window| window.same_window(focused))
        }) else {
            return;
        };
        let focused_key = self.windows[focused_index].key();
        let screen_index =
            screen_index_for_frame(&screens, self.windows[focused_index].frame).unwrap_or(0);
        let Some(group) = groups.get(screen_index).filter(|group| group.len() > 1) else {
            return;
        };
        let root = self
            .split_roots
            .get_mut(screen_index)
            .and_then(|root| root.as_mut());

        if let Some(root) = root {
            let split_keys = split_tree_keys(root);
            if split_keys.contains(&focused_key) {
                let leaves = split_tree_leaf_keys(root);
                if leaves.len() <= 1 {
                    return;
                }
                let Some(current) = leaves.iter().position(|key| *key == focused_key) else {
                    return;
                };
                let next = (current as isize + offset).rem_euclid(leaves.len() as isize) as usize;
                let other_key = leaves[next].clone();
                swap_leaf_keys(root, &focused_key, &other_key);
                eprintln!(
                    "i3osx: moved '{}' {} inside split",
                    self.windows[focused_index].title,
                    if offset < 0 { "left" } else { "right" }
                );
                self.persist_state();
                self.refresh();
                return;
            }
        }

        let base_sequence = base_sequence_for_group(
            group,
            &self.windows,
            self.split_roots
                .get(screen_index)
                .and_then(|root| root.as_ref()),
        );
        if base_sequence.len() <= 1 {
            return;
        }
        let Some(current) = base_sequence
            .iter()
            .position(|&index| index == focused_index)
        else {
            return;
        };
        let next = (current as isize + offset).rem_euclid(base_sequence.len() as isize) as usize;
        let other_key = self.windows[base_sequence[next]].key();
        let Some(focused_order_index) = self.tab_order.iter().position(|key| *key == focused_key)
        else {
            return;
        };
        let Some(other_order_index) = self.tab_order.iter().position(|key| *key == other_key)
        else {
            return;
        };
        self.tab_order.swap(focused_order_index, other_order_index);
        self.persist_state();
        eprintln!(
            "i3osx: moved '{}' {} in base tab bar",
            self.windows[focused_index].title,
            if offset < 0 { "left" } else { "right" }
        );
        self.refresh();
    }

    unsafe fn focus_offset(&mut self, offset: isize) {
        self.refresh();
        if self.windows.is_empty() {
            return;
        }

        let screens = screen_infos();
        let groups = build_screen_groups(&screens, &self.windows);
        let focused_index = self
            .focused
            .as_ref()
            .and_then(|focused| {
                self.windows
                    .iter()
                    .position(|window| window.same_window(focused))
            })
            .unwrap_or(0);
        let screen_index =
            screen_index_for_frame(&screens, self.windows[focused_index].frame).unwrap_or(0);
        let group = groups.get(screen_index).filter(|group| !group.is_empty());
        let Some(group) = group else {
            return;
        };
        let sequence = focus_sequence_for_group(
            group,
            &self.windows,
            self.split_roots
                .get(screen_index)
                .and_then(|root| root.as_ref()),
        );
        if sequence.is_empty() {
            return;
        }
        let current = sequence
            .iter()
            .position(|&index| index == focused_index)
            .unwrap_or(0);
        let next = current as isize + offset;
        if next < 0 || next >= sequence.len() as isize {
            return;
        }
        self.focus_window(sequence[next as usize]);
    }

    unsafe fn focus_window(&mut self, index: usize) {
        let window = self.windows[index].clone();

        activate_app(window.pid);
        let _ = AXUIElementPerformAction(window.element, ax_string("AXRaise"));
        let _ = AXUIElementSetAttributeValue(
            window.element,
            ax_string("AXMain"),
            kCFBooleanTrue as CFTypeRef,
        );
        let _ = AXUIElementSetAttributeValue(
            window.element,
            ax_string("AXFocused"),
            kCFBooleanTrue as CFTypeRef,
        );

        self.focused = Some(window);
        let screens = screen_infos();
        self.ensure_overlay_count(screens.len());
        self.ensure_split_root_count(screens.len());
        let groups = build_screen_groups(&screens, &self.windows);
        self.apply_layout(&screens, &groups);
        self.update_overlays(&screens, &groups);
    }
}

fn persistent_split_node(node: &SplitNode) -> PersistentSplitNode {
    match node {
        SplitNode::Leaf(key) => PersistentSplitNode::Leaf(key.persistent()),
        SplitNode::Split {
            orientation,
            children,
        } => PersistentSplitNode::Split {
            orientation: *orientation,
            children: children.iter().map(persistent_split_node).collect(),
        },
    }
}

fn runtime_split_node(node: &PersistentSplitNode, windows: &[ManagedWindow]) -> Option<SplitNode> {
    match node {
        PersistentSplitNode::Leaf(key) => windows
            .iter()
            .find(|window| key.matches_runtime(&window.key()))
            .map(|window| SplitNode::Leaf(window.key())),
        PersistentSplitNode::Split {
            orientation,
            children,
        } => {
            let children: Vec<SplitNode> = children
                .iter()
                .filter_map(|child| runtime_split_node(child, windows))
                .collect();
            match children.len() {
                0 => None,
                1 => children.into_iter().next(),
                _ => Some(SplitNode::Split {
                    orientation: *orientation,
                    children,
                }),
            }
        }
    }
}

fn merge_split_roots(existing: Option<SplitNode>, extra: SplitNode) -> Option<SplitNode> {
    match existing {
        None => Some(extra),
        Some(existing) => Some(SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![existing, extra],
        }),
    }
}

unsafe fn raise_split_windows(
    windows: &mut [ManagedWindow],
    keys: &HashSet<WindowKey>,
    focused: Option<&ManagedWindow>,
) {
    for window in windows.iter().filter(|window| keys.contains(&window.key())) {
        let _ = AXUIElementPerformAction(window.element, ax_string("AXRaise"));
    }

    if let Some(focused) = focused {
        if let Some(window) = windows.iter().find(|window| window.same_window(focused)) {
            let _ = AXUIElementPerformAction(window.element, ax_string("AXRaise"));
            activate_app(window.pid);
            let _ = AXUIElementSetAttributeValue(
                window.element,
                ax_string("AXMain"),
                kCFBooleanTrue as CFTypeRef,
            );
            let _ = AXUIElementSetAttributeValue(
                window.element,
                ax_string("AXFocused"),
                kCFBooleanTrue as CFTypeRef,
            );
        }
    }
}

fn split_tree_keys(node: &SplitNode) -> HashSet<WindowKey> {
    let mut keys = HashSet::new();
    collect_split_tree_keys(node, &mut keys);
    keys
}

fn split_tree_leaf_keys(node: &SplitNode) -> Vec<WindowKey> {
    let mut keys = Vec::new();
    collect_split_tree_leaf_keys(node, &mut keys);
    keys
}

fn focus_sequence_for_group(
    group: &[usize],
    windows: &[ManagedWindow],
    root: Option<&SplitNode>,
) -> Vec<usize> {
    let Some(root) = root else {
        return group.to_vec();
    };
    let split_keys = split_tree_keys(root);
    let split_leaves = split_tree_leaf_keys(root);
    let master_key = split_leaves.first().cloned();
    let mut sequence = Vec::new();

    for &index in group {
        let key = windows[index].key();
        if Some(key.clone()) == master_key {
            for leaf_key in &split_leaves {
                if let Some(leaf_index) =
                    windows.iter().position(|window| window.key() == *leaf_key)
                {
                    sequence.push(leaf_index);
                }
            }
        } else if !split_keys.contains(&key) {
            sequence.push(index);
        }
    }

    sequence
}

fn base_sequence_for_group(
    group: &[usize],
    windows: &[ManagedWindow],
    root: Option<&SplitNode>,
) -> Vec<usize> {
    let Some(root) = root else {
        return group.to_vec();
    };
    let split_keys = split_tree_keys(root);
    let master_key = split_tree_leaf_keys(root).first().cloned();

    group
        .iter()
        .copied()
        .filter(|&index| {
            let key = windows[index].key();
            !split_keys.contains(&key) || Some(key) == master_key
        })
        .collect()
}

fn swap_leaf_keys(node: &mut SplitNode, a: &WindowKey, b: &WindowKey) {
    match node {
        SplitNode::Leaf(key) if key == a => *key = b.clone(),
        SplitNode::Leaf(key) if key == b => *key = a.clone(),
        SplitNode::Leaf(_) => {}
        SplitNode::Split { children, .. } => {
            for child in children {
                swap_leaf_keys(child, a, b);
            }
        }
    }
}

fn replace_key_in_split_node(node: &mut SplitNode, previous: &WindowKey, current: &WindowKey) {
    match node {
        SplitNode::Leaf(key) if key == previous => *key = current.clone(),
        SplitNode::Leaf(_) => {}
        SplitNode::Split { children, .. } => {
            for child in children {
                replace_key_in_split_node(child, previous, current);
            }
        }
    }
}

fn replace_key_in_persistent_split_node(
    node: &mut PersistentSplitNode,
    previous: &PersistentWindowKey,
    current: &PersistentWindowKey,
) {
    match node {
        PersistentSplitNode::Leaf(key) if key == previous => *key = current.clone(),
        PersistentSplitNode::Leaf(_) => {}
        PersistentSplitNode::Split { children, .. } => {
            for child in children {
                replace_key_in_persistent_split_node(child, previous, current);
            }
        }
    }
}

fn collect_split_tree_leaf_keys(node: &SplitNode, keys: &mut Vec<WindowKey>) {
    match node {
        SplitNode::Leaf(key) => keys.push(key.clone()),
        SplitNode::Split { children, .. } => {
            for child in children {
                collect_split_tree_leaf_keys(child, keys);
            }
        }
    }
}

fn decorated_tab_title(
    window: &ManagedWindow,
    pending_split: Option<&PendingSplit>,
    split_master: bool,
) -> String {
    let mut title = if split_master {
        format!("▣ Split: {}", window.title)
    } else {
        window.title.clone()
    };
    if pending_split.is_some_and(|pending| pending.anchor == window.key()) {
        match pending_split.map(|pending| pending.orientation) {
            Some(SplitOrientation::Vertical) => title.push_str(" ↔"),
            Some(SplitOrientation::Horizontal) => title.push_str(" ↕"),
            None => {}
        }
    }
    title
}

fn collect_split_tree_keys(node: &SplitNode, keys: &mut HashSet<WindowKey>) {
    match node {
        SplitNode::Leaf(key) => {
            keys.insert(key.clone());
        }
        SplitNode::Split { children, .. } => {
            for child in children {
                collect_split_tree_keys(child, keys);
            }
        }
    }
}

fn prune_split_tree(node: SplitNode, valid_keys: &HashSet<WindowKey>) -> Option<SplitNode> {
    match node {
        SplitNode::Leaf(key) => valid_keys.contains(&key).then_some(SplitNode::Leaf(key)),
        SplitNode::Split {
            orientation,
            children,
        } => {
            let mut children: Vec<SplitNode> = children
                .into_iter()
                .filter_map(|child| prune_split_tree(child, valid_keys))
                .collect();
            match children.len() {
                0 => None,
                1 => Some(children.remove(0)),
                _ => Some(SplitNode::Split {
                    orientation,
                    children,
                }),
            }
        }
    }
}

fn remove_key_from_split_tree(node: SplitNode, key: &WindowKey) -> Option<SplitNode> {
    match node {
        SplitNode::Leaf(existing) => (&existing != key).then_some(SplitNode::Leaf(existing)),
        SplitNode::Split {
            orientation,
            children,
        } => {
            let mut children: Vec<SplitNode> = children
                .into_iter()
                .filter_map(|child| remove_key_from_split_tree(child, key))
                .collect();
            match children.len() {
                0 => None,
                1 => Some(children.remove(0)),
                _ => Some(SplitNode::Split {
                    orientation,
                    children,
                }),
            }
        }
    }
}

fn insert_split_relative(
    node: SplitNode,
    anchor: &WindowKey,
    inserted: WindowKey,
    orientation: SplitOrientation,
) -> SplitNode {
    match node {
        SplitNode::Leaf(key) if &key == anchor => SplitNode::Split {
            orientation,
            children: vec![SplitNode::Leaf(key), SplitNode::Leaf(inserted)],
        },
        SplitNode::Leaf(key) => SplitNode::Leaf(key),
        SplitNode::Split {
            orientation: existing_orientation,
            mut children,
        } => {
            for child in &mut children {
                if split_tree_keys(child).contains(anchor) {
                    let replacement =
                        insert_split_relative(child.clone(), anchor, inserted, orientation);
                    *child = replacement;
                    return SplitNode::Split {
                        orientation: existing_orientation,
                        children,
                    };
                }
            }
            SplitNode::Split {
                orientation: existing_orientation,
                children,
            }
        }
    }
}

fn layout_split_node(node: &SplitNode, frame: Frame, placements: &mut Vec<(WindowKey, Frame)>) {
    match node {
        SplitNode::Leaf(key) => placements.push((key.clone(), frame)),
        SplitNode::Split {
            orientation,
            children,
        } => {
            if children.is_empty() {
                return;
            }
            let count = children.len() as f64;
            for (index, child) in children.iter().enumerate() {
                let index = index as f64;
                let child_frame = match orientation {
                    SplitOrientation::Vertical => Frame {
                        x: frame.x + frame.width * index / count,
                        y: frame.y,
                        width: frame.width / count,
                        height: frame.height,
                    },
                    SplitOrientation::Horizontal => Frame {
                        x: frame.x,
                        y: frame.y + frame.height * index / count,
                        width: frame.width,
                        height: frame.height / count,
                    },
                };
                layout_split_node(child, child_frame, placements);
            }
        }
    }
}

thread_local! {
    static MANAGER: RefCell<Option<WindowManager>> = const { RefCell::new(None) };
}

fn with_manager<F>(f: F)
where
    F: FnOnce(&mut WindowManager),
{
    MANAGER.with(|manager| {
        let Ok(mut borrowed) = manager.try_borrow_mut() else {
            return;
        };
        if let Some(manager) = borrowed.as_mut() {
            f(manager);
        }
    });
}

unsafe extern "C" fn ax_observer_callback(
    _: AXObserverRef,
    _: AXUIElementRef,
    _: CFStringRef,
    _: *mut c_void,
) {
    with_manager(|manager| unsafe { manager.refresh() });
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

unsafe fn tab_click_target() -> id {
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

unsafe fn status_menu_target() -> id {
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
    let class = decl.register();
    TARGET = msg_send![class, new];
    TARGET
}

unsafe fn install_status_item() {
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
    let _: () = msg_send![item, setMenu: menu];

    STATUS_ITEM = item;
}

unsafe fn add_status_menu_item(menu: id, title: &str, action: Sel) {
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

unsafe fn clear_subviews(view: id) {
    let subviews: id = msg_send![view, subviews];
    let copy: id = msg_send![subviews, copy];
    let count: usize = msg_send![copy, count];

    for index in 0..count {
        let subview: id = msg_send![copy, objectAtIndex: index];
        let _: () = msg_send![subview, removeFromSuperview];
    }

    let _: () = msg_send![copy, release];
}

unsafe fn create_dead_zone_button(rect: NSRect, index: usize) -> id {
    let button: id = msg_send![class!(NSButton), alloc];
    let button: id = msg_send![button, initWithFrame: rect];
    let _: () = msg_send![button, setTitle: NSString::alloc(nil).init_str("")];
    let _: () = msg_send![button, setTag: index as c_long];
    let _: () = msg_send![button, setTarget: tab_click_target()];
    let _: () = msg_send![button, setAction: sel!(tabClicked:)];
    let _: () = msg_send![button, setBordered: NO];
    let _: () = msg_send![button, setBezelStyle: 0_i64];
    let _: () = msg_send![button, setButtonType: 0_u64];
    let _: () = msg_send![button, setTransparent: YES];
    button
}

unsafe fn create_tab_button(title: &str, rect: NSRect, selected: bool, index: usize) -> id {
    let button: id = msg_send![class!(NSButton), alloc];
    let button: id = msg_send![button, initWithFrame: rect];

    let _: () = msg_send![button, setTitle: NSString::alloc(nil).init_str(title)];
    let _: () = msg_send![button, setTag: index as c_long];
    let _: () = msg_send![button, setTarget: tab_click_target()];
    let _: () = msg_send![button, setAction: sel!(tabClicked:)];
    let _: () = msg_send![button, setBordered: NO];
    let _: () = msg_send![button, setBezelStyle: 0_i64];
    let _: () = msg_send![button, setButtonType: 0_u64];
    let _: () = msg_send![button, setWantsLayer: YES];

    let font: id = msg_send![class!(NSFont), monospacedSystemFontOfSize: 11.0 weight: 0.0];
    let _: () = msg_send![button, setFont: font];

    let background = if selected {
        i3_focused_background()
    } else {
        i3_unfocused_background()
    };

    let border = if selected {
        i3_focused_border()
    } else {
        i3_unfocused_border()
    };

    let text = if selected {
        i3_focused_text()
    } else {
        i3_unfocused_text()
    };

    let _: () = msg_send![button, setContentTintColor: text];
    let layer: id = msg_send![button, layer];
    let background_color: id = msg_send![background, CGColor];
    let border_color: id = msg_send![border, CGColor];
    let _: () = msg_send![layer, setBackgroundColor: background_color];
    let _: () = msg_send![layer, setBorderWidth: 1.0_f64];
    let _: () = msg_send![layer, setBorderColor: border_color];

    button
}

unsafe fn ns_color(r: f64, g: f64, b: f64, a: f64) -> id {
    msg_send![class!(NSColor), colorWithCalibratedRed: r green: g blue: b alpha: a]
}

unsafe fn i3_focused_border() -> id {
    ns_color(0.298, 0.471, 0.6, 1.0) // #4c7899
}

unsafe fn i3_focused_background() -> id {
    ns_color(0.157, 0.333, 0.467, 1.0) // #285577
}

unsafe fn i3_focused_text() -> id {
    ns_color(1.0, 1.0, 1.0, 1.0) // #ffffff
}

unsafe fn i3_unfocused_background() -> id {
    ns_color(0.133, 0.133, 0.133, 1.0) // #222222
}

unsafe fn i3_unfocused_text() -> id {
    ns_color(0.533, 0.533, 0.533, 1.0) // #888888
}

unsafe fn i3_unfocused_border() -> id {
    ns_color(0.2, 0.2, 0.2, 1.0) // #333333, subtle but visible like i3 inactive tab borders
}

unsafe fn mouse_in_physical_menu_reveal_zone(screen: ScreenInfo) -> bool {
    let mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
    let physical = ns_rect_from_ax_frame(screen.physical_frame);
    let top = physical.origin.y + physical.size.height;
    let reveal_bottom = top - MENU_BAR_REVEAL_STRIP;

    mouse.x >= physical.origin.x
        && mouse.x <= physical.origin.x + physical.size.width
        && mouse.y >= reveal_bottom
        && mouse.y <= top + 1.0
}

unsafe fn active_menu_bar_frame_for_screen(screen: ScreenInfo) -> Option<Frame> {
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

unsafe fn nsdict_string(dict: id, key: &str) -> Option<String> {
    let key = NSString::alloc(nil).init_str(key);
    let value: id = msg_send![dict, objectForKey: key];
    nsstring_to_string(value)
}

unsafe fn nsdict_i64(dict: id, key: &str) -> Option<i64> {
    let key = NSString::alloc(nil).init_str(key);
    let value: id = msg_send![dict, objectForKey: key];
    if value == nil {
        return None;
    }
    Some(msg_send![value, longLongValue])
}

unsafe fn nsdict_f64(dict: id, key: &str) -> Option<f64> {
    let key = NSString::alloc(nil).init_str(key);
    let value: id = msg_send![dict, objectForKey: key];
    if value == nil {
        return None;
    }
    Some(msg_send![value, doubleValue])
}

unsafe fn nsdict_bounds(dict: id, key: &str) -> Option<Frame> {
    let key = NSString::alloc(nil).init_str(key);
    let bounds: id = msg_send![dict, objectForKey: key];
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

fn horizontal_overlap(a: Frame, b: Frame) -> f64 {
    let left = a.x.max(b.x);
    let right = (a.x + a.width).min(b.x + b.width);
    (right - left).max(0.0)
}

unsafe fn mouse_in_reveal_strip(tab_frame: NSRect) -> bool {
    let mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
    mouse.x >= tab_frame.origin.x
        && mouse.x <= tab_frame.origin.x + tab_frame.size.width
        && mouse.y >= tab_frame.origin.y + tab_frame.size.height - MENU_BAR_REVEAL_STRIP
        && mouse.y <= tab_frame.origin.y + tab_frame.size.height + 1.0
}

unsafe fn overlay_frame_for(cg_frame: Frame, height: f64) -> NSRect {
    ns_rect_from_ax_frame(Frame {
        x: cg_frame.x,
        y: cg_frame.y,
        width: cg_frame.width,
        height,
    })
}

unsafe fn ns_rect_from_ax_frame(frame: Frame) -> NSRect {
    let screen_height = main_screen_height();
    let y = screen_height - frame.y - frame.height;
    NSRect::new(
        NSPoint::new(frame.x, y),
        NSSize::new(frame.width.max(1.0), frame.height.max(1.0)),
    )
}

unsafe fn screen_infos() -> Vec<ScreenInfo> {
    let screens: id = msg_send![class!(NSScreen), screens];
    let count: usize = msg_send![screens, count];
    let screen_height = main_screen_height();
    let mut result = Vec::new();

    for index in 0..count {
        let screen: id = msg_send![screens, objectAtIndex: index];
        let screen_frame: NSRect = msg_send![screen, frame];
        let visible_frame: NSRect = msg_send![screen, visibleFrame];
        let physical_top_ax_y = screen_height - (screen_frame.origin.y + screen_frame.size.height);
        let visible_top_ax_y = screen_height - (visible_frame.origin.y + visible_frame.size.height);

        result.push(ScreenInfo {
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
            frame,
            physical_frame: frame,
        });
    }

    result
}

fn build_screen_groups(screens: &[ScreenInfo], windows: &[ManagedWindow]) -> Vec<Vec<usize>> {
    let mut groups = vec![Vec::new(); screens.len().max(1)];

    for (index, window) in windows.iter().enumerate() {
        let screen_index = screen_index_for_frame(screens, window.frame).unwrap_or(0);
        groups[screen_index].push(index);
    }

    groups
}

fn screen_index_for_frame(screens: &[ScreenInfo], frame: Frame) -> Option<usize> {
    screens
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            intersection_area(a.frame, frame).total_cmp(&intersection_area(b.frame, frame))
        })
        .map(|(index, _)| index)
}

fn reasonable_floating_frame(current: Frame) -> Frame {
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

fn intersection_area(a: Frame, b: Frame) -> f64 {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    let width = (right - left).max(0.0);
    let height = (bottom - top).max(0.0);
    width * height
}

#[derive(Clone, Debug)]
struct CGWindowSnapshot {
    window_id: u32,
    owner_pid: pid_t,
    title: Option<String>,
    frame: Frame,
}

unsafe fn cg_window_snapshots() -> Vec<CGWindowSnapshot> {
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

fn cg_window_id_for(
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
            let title_matches = snapshot.title.as_deref() == Some(title);
            let overlap = intersection_area(snapshot.frame, frame);
            let min_area = (snapshot.frame.width * snapshot.frame.height)
                .min(frame.width * frame.height)
                .max(1.0);
            let strong_frame_match = overlap / min_area >= 0.65 || frame_score <= 80.0;

            if !title_matches && !strong_frame_match {
                return None;
            }

            let score = if title_matches {
                frame_score - 10_000.0
            } else {
                frame_score
            };
            Some((score, snapshot.window_id))
        })
        .min_by(|(left, _), (right, _)| left.total_cmp(right))
        .map(|(_, window_id)| window_id)
}

fn frame_delta(a: Frame, b: Frame) -> f64 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.width - b.width).abs() + (a.height - b.height).abs()
}

fn chrome_bucket(pid: pid_t, bundle_id: Option<&String>) -> (pid_t, Option<String>) {
    (pid, bundle_id.cloned())
}

fn chrome_identity_counts(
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

fn managed_window_counts(windows: &[ManagedWindow]) -> HashMap<(pid_t, Option<String>), usize> {
    let mut counts = HashMap::new();
    for window in windows {
        *counts
            .entry(chrome_bucket(window.pid, window.bundle_id.as_ref()))
            .or_insert(0) += 1;
    }
    counts
}

fn same_chrome_candidate(previous: &ChromeIdentity, current: &ManagedWindow) -> bool {
    if previous.key.pid != current.pid || previous.key.bundle_id != current.bundle_id {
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

fn chrome_match_score(previous: &ChromeIdentity, current: &ManagedWindow) -> f64 {
    let mut score = frame_delta(previous.frame, current.frame);
    if previous.key.title == current.title {
        score -= 1_000.0;
    }
    if previous.key.window_id == current.window_id {
        score -= 10_000.0;
    }
    score
}

unsafe fn window_id_for_ax_window(pid: pid_t, frame: Frame, title: &str) -> Option<u32> {
    let snapshots = cg_window_snapshots();
    cg_window_id_for(&snapshots, pid, frame, title)
}

unsafe fn main_screen_height() -> f64 {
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

unsafe fn discover_windows(
    config: &AppConfig,
    floating_windows: &HashSet<PersistentWindowKey>,
) -> Vec<ManagedWindow> {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let apps: id = msg_send![workspace, runningApplications];
    let count: usize = msg_send![apps, count];
    let current_pid = std::process::id() as pid_t;
    let cg_windows = cg_window_snapshots();
    let mut windows = Vec::new();

    for index in 0..count {
        let app: id = msg_send![apps, objectAtIndex: index];
        let pid: pid_t = msg_send![app, processIdentifier];
        let policy: c_long = msg_send![app, activationPolicy];

        if pid == current_pid || policy != 0 {
            continue;
        }

        let bundle_id = app_bundle_id(app);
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
        for window_index in 0..window_count {
            let element =
                CFArrayGetValueAtIndex(value as CFArrayRef, window_index) as AXUIElementRef;
            if element.is_null() || !is_tilable_window(app, element) {
                continue;
            }

            let Some(frame) = ax_frame(element) else {
                continue;
            };

            if frame.width < 220.0 || frame.height < 140.0 {
                continue;
            }

            let title = ax_string_value(element, "AXTitle")
                .filter(|title| !title.is_empty())
                .or_else(|| app_display_name.clone())
                .unwrap_or_else(|| "Untitled".to_string());
            let window_id = cg_window_id_for(&cg_windows, pid, frame, &title);
            let persistent_key = PersistentWindowKey {
                bundle_id: bundle_id.clone(),
                window_id,
                title: title.clone(),
            };
            if floating_windows.contains(&persistent_key) {
                continue;
            }
            match rule_action_for_window(
                config,
                bundle_id.as_deref(),
                app_display_name.as_deref(),
                &title,
            ) {
                Some(RuleAction::Ignore) | Some(RuleAction::Floating) => continue,
                Some(RuleAction::Manage) | None => {}
            }

            CFRetain(element as CFTypeRef);
            windows.push(ManagedWindow {
                pid,
                bundle_id: bundle_id.clone(),
                window_id,
                title,
                frame,
                element,
                manager_index: 0,
            });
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

    windows
}

unsafe fn discover_frontmost_window() -> Option<ManagedWindow> {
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
    let title = ax_string_value(element, "AXTitle")
        .filter(|title| !title.is_empty())
        .or_else(|| app_name(app))
        .unwrap_or_else(|| "Untitled".to_string());
    Some(ManagedWindow {
        pid,
        bundle_id: app_bundle_id(app),
        window_id: window_id_for_ax_window(pid, frame, &title),
        title,
        frame,
        element,
        manager_index: 0,
    })
}

unsafe fn discover_focused_window() -> Option<ManagedWindow> {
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
    let title = ax_string_value(element, "AXTitle").unwrap_or_else(|| "Untitled".to_string());
    Some(ManagedWindow {
        pid,
        bundle_id,
        window_id: window_id_for_ax_window(pid, frame, &title),
        title,
        frame,
        element,
        manager_index: 0,
    })
}

unsafe fn is_real_window(element: AXUIElementRef) -> bool {
    ax_string_value(element, "AXRole").as_deref() == Some("AXWindow")
}

unsafe fn is_tilable_window(_app: id, element: AXUIElementRef) -> bool {
    if !is_real_window(element) {
        return false;
    }

    if ax_bool(element, "AXMinimized").unwrap_or(false)
        || ax_bool(element, "AXFullScreen").unwrap_or(false)
    {
        return false;
    }

    let subrole = ax_string_value(element, "AXSubrole");
    if subrole.as_deref() != Some("AXStandardWindow") {
        return false;
    }

    ax_attribute_settable(element, "AXPosition") && ax_attribute_settable(element, "AXSize")
}

fn rule_action_for_window(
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

unsafe fn ax_attribute_settable(element: AXUIElementRef, attribute: &str) -> bool {
    let mut settable: u8 = 0;
    AXUIElementIsAttributeSettable(element, ax_string(attribute), &mut settable) == 0
        && settable != 0
}

unsafe fn set_ax_frame(element: AXUIElementRef, frame: Frame) -> bool {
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

unsafe fn ax_frame(element: AXUIElementRef) -> Option<Frame> {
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

unsafe fn ax_string_value(element: AXUIElementRef, attribute: &str) -> Option<String> {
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

unsafe fn ax_bool(element: AXUIElementRef, attribute: &str) -> Option<bool> {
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

unsafe fn running_app_bundle_id(pid: pid_t) -> Option<String> {
    let app: id =
        msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
    if app == nil { None } else { app_bundle_id(app) }
}

unsafe fn app_bundle_id(app: id) -> Option<String> {
    let bundle_id: id = msg_send![app, bundleIdentifier];
    nsstring_to_string(bundle_id)
}

unsafe fn app_name(app: id) -> Option<String> {
    let name: id = msg_send![app, localizedName];
    if name == nil {
        return None;
    }

    nsstring_to_string(name)
}

unsafe fn nsstring_to_string(value: id) -> Option<String> {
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

unsafe fn cf_string_to_string(string: CFStringRef) -> Option<String> {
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

unsafe fn ax_string(value: &str) -> CFStringRef {
    let value = CString::new(value).expect("AX attribute names never contain NUL bytes");
    CFStringCreateWithCString(ptr::null(), value.as_ptr(), K_CFSTRING_ENCODING_UTF8)
}

unsafe fn activate_app(pid: pid_t) {
    let app: id =
        msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
    if app != nil {
        let _: BOOL = msg_send![app, activateWithOptions: 1_u64];
    }
}

unsafe fn request_accessibility_trust() -> bool {
    let key = NSString::alloc(nil).init_str("AXTrustedCheckOptionPrompt");
    let value: id = msg_send![class!(NSNumber), numberWithBool: YES];
    let options: id = msg_send![class!(NSDictionary), dictionaryWithObject: value forKey: key];
    AXIsProcessTrustedWithOptions(options as CFTypeRef) != 0
}

unsafe fn show_accessibility_alert() {
    let alert: id = msg_send![class!(NSAlert), alloc];
    let alert: id = msg_send![alert, init];

    let _: () = msg_send![alert, setMessageText: NSString::alloc(nil).init_str("i3osx needs Accessibility permission")];
    let _: () = msg_send![alert, setInformativeText: NSString::alloc(nil).init_str("Enable this binary in System Settings → Privacy & Security → Accessibility, then launch i3osx again. This is required to enumerate and focus windows with native macOS Accessibility APIs.")];
    let _: () = msg_send![alert, setAlertStyle: 1_i64];
    let _: i64 = msg_send![alert, runModal];
}

unsafe fn install_hotkeys() {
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
}

unsafe fn register_hotkey(id: u32, key_code: u32, modifiers: u32, label: &str) {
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

unsafe fn refresh_now_and_after_settle() {
    with_manager(|manager| manager.refresh());
    schedule_refresh_after(0.012);
}

unsafe fn schedule_refresh_after(delay: f64) {
    let block = ConcreteBlock::new(|_: id| {
        with_manager(|manager| unsafe { manager.refresh() });
    })
    .copy();

    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: delay
        repeats: NO
        block: &*block
    ];
    Box::leak(Box::new(block));
}

unsafe fn install_focus_change_monitors() {
    let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
    let notification_center: id = msg_send![workspace, notificationCenter];
    let activation_name =
        NSString::alloc(nil).init_str("NSWorkspaceDidActivateApplicationNotification");
    let activation_block = ConcreteBlock::new(|_: id| unsafe {
        refresh_now_and_after_settle();
    })
    .copy();
    let _: id = msg_send![
        notification_center,
        addObserverForName: activation_name
        object: nil
        queue: nil
        usingBlock: &*activation_block
    ];
    Box::leak(Box::new(activation_block));

    let event_mask =
        NS_EVENT_MASK_LEFT_MOUSE_DOWN | NS_EVENT_MASK_RIGHT_MOUSE_DOWN | NS_EVENT_MASK_KEY_DOWN;
    let event_block = ConcreteBlock::new(|_: id| unsafe {
        refresh_now_and_after_settle();
    })
    .copy();
    let _: id = msg_send![
        class!(NSEvent),
        addGlobalMonitorForEventsMatchingMask: event_mask
        handler: &*event_block
    ];
    Box::leak(Box::new(event_block));
}

unsafe fn install_refresh_timer() {
    let block = ConcreteBlock::new(|_: id| {
        with_manager(|manager| unsafe { manager.refresh() });
    })
    .copy();

    let _: id = msg_send![
        class!(NSTimer),
        scheduledTimerWithTimeInterval: 0.25_f64
        repeats: YES
        block: &*block
    ];
    Box::leak(Box::new(block));
}

type AXError = c_int;
type AXValueType = c_int;
type CFIndex = isize;
type CFArrayRef = *const c_void;
type CFBooleanRef = *const c_void;
type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;
type AXObserverRef = *const c_void;
type CFRunLoopRef = *const c_void;
type CFRunLoopSourceRef = *const c_void;
type OSStatus = c_int;
type EventHandlerCallRef = *mut c_void;
type EventRef = *mut c_void;
type EventTargetRef = *mut c_void;
type EventHandlerRef = *mut c_void;
type EventHotKeyRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct EventTypeSpec {
    eventClass: u32,
    eventKind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

const K_CFSTRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_EVENT_CLASS_KEYBOARD: u32 = 0x6b657962; // 'keyb'
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_EVENT_PARAM_DIRECT_OBJECT: u32 = 0x2d2d2d2d; // '----'
const TYPE_EVENT_HOTKEY_ID: u32 = 0x686b6964; // 'hkid'

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventTargetRef;
    fn InstallEventHandler(
        target: EventTargetRef,
        handler: unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> OSStatus,
        numTypes: u32,
        list: *mut EventTypeSpec,
        userData: *mut c_void,
        handlerRef: *mut EventHandlerRef,
    ) -> OSStatus;
    fn RegisterEventHotKey(
        inHotKeyCode: c_uint,
        inHotKeyModifiers: c_uint,
        inHotKeyID: EventHotKeyID,
        inTarget: EventTargetRef,
        inOptions: u32,
        outRef: *mut EventHotKeyRef,
    ) -> OSStatus;
    fn GetEventParameter(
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
    static kCFBooleanTrue: CFBooleanRef;
    static kCFRunLoopDefaultMode: CFStringRef;

    fn CFRunLoopGetMain() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);

    fn CGWindowListCopyWindowInfo(option: u32, relativeToWindow: u32) -> CFArrayRef;

    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    fn AXUIElementCreateApplication(pid: pid_t) -> AXUIElementRef;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut pid_t) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut u8,
    ) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXObserverCreate(
        application: pid_t,
        callback: unsafe extern "C" fn(AXObserverRef, AXUIElementRef, CFStringRef, *mut c_void),
        outObserver: *mut AXObserverRef,
    ) -> AXError;
    fn AXObserverAddNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
        refcon: *mut c_void,
    ) -> AXError;
    fn AXObserverGetRunLoopSource(observer: AXObserverRef) -> CFRunLoopSourceRef;
    fn AXValueCreate(value_type: AXValueType, value: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, value_type: AXValueType, out_value: *mut c_void) -> u8;

    fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, index: CFIndex) -> *const c_void;
    fn CFBooleanGetValue(boolean: CFBooleanRef) -> u8;
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetLength(string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
}

fn main() {
    unsafe {
        let _pool = NSAutoreleasePool::new(nil);
        let app = NSApplication::sharedApplication(nil);
        app.setActivationPolicy_(NSApplicationActivationPolicyAccessory);
        eprintln!(
            "i3osx: launched pid={} using native Rust/Cocoa",
            std::process::id()
        );

        if !request_accessibility_trust() {
            eprintln!(
                "i3osx: Accessibility permission is not granted; macOS should show a permission prompt"
            );
            show_accessibility_alert();
            return;
        }
        eprintln!("i3osx: Accessibility permission granted");

        MANAGER.with(|manager| {
            *manager.borrow_mut() = Some(WindowManager::new());
        });

        with_manager(|manager| {
            manager.refresh();
            eprintln!(
                "i3osx: initial scan found {} windows",
                manager.windows.len()
            );
        });
        install_status_item();
        install_hotkeys();
        install_focus_change_monitors();
        install_refresh_timer();
        eprintln!(
            "i3osx: running; use Hyper-Left/Right, Hyper-V/H/T, Hyper-Enter, Hyper-F, or click tabs"
        );

        app.run();
    }
}
