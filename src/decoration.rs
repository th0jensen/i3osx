//! Companion surfaces belong to an owner window, never to a global floating layer.
//! A transparent ring ignores input; the title surface alone handles activation/drag.
use crate::config::AppConfig;
use crate::model::{Frame, ManagedWindow, WindowKey};
use crate::native::*;
use crate::overlay::{
    i3_focused_background, i3_focused_border, i3_focused_text, i3_unfocused_background,
    i3_unfocused_border, i3_unfocused_text, tab_title_font,
};
use cocoa::base::{NO, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use core_foundation::base::{CFRelease, CFRetain, CFTypeRef};
use objc::declare::ClassDecl;
use objc::runtime::{Class, Object, Sel};
use objc::{class, msg_send, sel, sel_impl};
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

#[derive(Clone, Copy, Debug)]
pub(crate) struct DecorationPolicy {
    pub(crate) enabled: bool,
}

pub(crate) unsafe fn policy_for(config: &AppConfig, window: &ManagedWindow) -> DecorationPolicy {
    let raw = ax_string_value(window.element, "AXTitle").unwrap_or_else(|| window.title.clone());
    policy_for_identity(config, window.bundle_id.as_deref(), &raw)
}

fn policy_for_identity(config: &AppConfig, bundle: Option<&str>, title: &str) -> DecorationPolicy {
    let mut policy = DecorationPolicy {
        enabled: config.decorations.enabled,
    };
    for rule in &config.decoration_rules {
        if rule
            .bundle_id
            .as_deref()
            .is_some_and(|id| Some(id) != bundle)
            || rule
                .title_contains
                .as_deref()
                .is_some_and(|needle| !title.contains(needle))
        {
            continue;
        }
        if let Some(enabled) = rule.enabled {
            policy.enabled = enabled && config.decorations.enabled;
        }
    }
    policy
}

unsafe fn native_tab_count(element: AXUIElementRef) -> Option<isize> {
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, ax_string("AXTabs"), &mut value) != 0
        || value.is_null()
    {
        return None;
    }
    let count = CFArrayGetCount(value as CFArrayRef);
    CFRelease(value);
    Some(count)
}

pub(crate) unsafe fn describe_titlebar(window: &ManagedWindow) -> String {
    let mut parts = vec![format!(
        "titlebar bundle={:?} id={:?}",
        window.bundle_id, window.window_id
    )];
    for attr in ["AXCloseButton", "AXTitleUIElement"] {
        let frame = copy_element(window.element, attr).and_then(|element| {
            let frame = ax_frame(element);
            CFRelease(element as CFTypeRef);
            frame
        });
        parts.push(format!(
            "{attr}={:?}",
            frame.map(|f| (f.y - window.frame.y, f.height))
        ));
    }
    let mut children: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(window.element, ax_string("AXChildren"), &mut children) == 0
        && !children.is_null()
    {
        for index in 0..CFArrayGetCount(children as CFArrayRef).min(16) {
            let child = CFArrayGetValueAtIndex(children as CFArrayRef, index) as AXUIElementRef;
            let role = ax_string_value(child, "AXRole").unwrap_or_default();
            let frame = ax_frame(child).map(|f| (f.y - window.frame.y, f.height));
            let tabs = if role == "AXTabGroup" {
                format!(" tabs={:?}", native_tab_count(child))
            } else {
                String::new()
            };
            parts.push(format!("{role}={frame:?}{tabs}"));
        }
        CFRelease(children);
    }
    parts.join(" ")
}

unsafe fn copy_element(element: AXUIElementRef, attribute: &str) -> Option<AXUIElementRef> {
    let mut value: CFTypeRef = ptr::null();
    if AXUIElementCopyAttributeValue(element, ax_string(attribute), &mut value) != 0
        || value.is_null()
    {
        return None;
    }
    Some(value as AXUIElementRef)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DecorationGeometry {
    pub(crate) outer: Frame,
    pub(crate) title: Option<Frame>,
}

pub(crate) fn geometry(
    owner: Frame,
    title_height: Option<f64>,
    border: f64,
    overlap: f64,
    floating: bool,
) -> DecorationGeometry {
    let title = title_height.map(|height| Frame {
        x: owner.x,
        y: owner.y - height,
        width: owner.width,
        height,
    });
    let above = if floating {
        title_height.unwrap_or(0.0)
    } else {
        0.0
    };
    // Tiled borders go inside their allocated frame; floating borders go outside.
    let inset = if floating {
        -(border - overlap.clamp(0.0, border))
    } else {
        0.0
    };
    DecorationGeometry {
        outer: Frame {
            x: owner.x + inset,
            y: owner.y - above + inset,
            width: owner.width - 2.0 * inset,
            height: owner.height + above - 2.0 * inset,
        },
        title,
    }
}

pub(crate) fn clamp_floating_frame(
    mut owner: Frame,
    usable: Frame,
    above: f64,
    border: f64,
) -> Frame {
    owner.width = owner.width.min((usable.width - 2.0 * border).max(220.0));
    owner.height = owner
        .height
        .min((usable.height - above - 2.0 * border).max(140.0));
    let min_x = usable.x + border;
    let min_y = usable.y + above + border;
    owner.x = owner
        .x
        .max(min_x)
        .min((usable.x + usable.width - border - owner.width).max(min_x));
    owner.y = owner
        .y
        .max(min_y)
        .min((usable.y + usable.height - border - owner.height).max(min_y));
    owner
}

pub(crate) struct DecorationSpec {
    pub(crate) owner: ManagedWindow,
    pub(crate) floating: bool,
    pub(crate) tabs: Vec<WindowKey>,
    pub(crate) focused: bool,
}

struct TitleState {
    token: u64,
    tabs: Vec<WindowKey>,
    active: WindowKey,
    focused: bool,
    height: f64,
}

struct WindowDecoration {
    ring: id,
    ring_view: id,
    panel: id,
    view: id,
    state: Box<TitleState>,
    geometry: DecorationGeometry,
    floating: bool,
    configured: bool,
    border_width: f64,
    owner_frame: Frame,
    motion_owner: Option<u32>,
    pending_server_frame: std::cell::Cell<Option<Frame>>,
}

#[derive(Default)]
pub(crate) struct Decorations {
    windows: HashMap<WindowKey, WindowDecoration>,
    next_token: u64,
    leaving: HashMap<u32, std::time::Instant>,
}

impl Decorations {
    /// Immediate mouse-down feedback from cached surfaces, without discovery,
    /// geometry writes, registration handoff or a trip through native AX focus.
    pub(crate) unsafe fn sync_focus(&mut self) {
        let changed = self.windows.iter().any(|(key, d)| {
            d.state.focused
                != key
                    .window_id
                    .is_some_and(crate::companion_motion::is_active)
        });
        if !changed || crate::mission_control::active() {
            return;
        }
        let _updates = CompanionFrameUpdate::new();
        for (key, decoration) in &mut self.windows {
            let focused = key
                .window_id
                .is_some_and(crate::companion_motion::is_active);
            if decoration.state.focused == focused {
                continue;
            }
            decoration.state.focused = focused;
            let layer: id = msg_send![decoration.ring_view, layer];
            let color: id = msg_send![
                if focused {
                    i3_focused_border()
                } else {
                    i3_unfocused_border()
                },
                CGColor
            ];
            let _: () = msg_send![layer, setBorderColor: color];
            let _: () = msg_send![decoration.view, setNeedsDisplay: YES];
            let _: () = msg_send![decoration.view, displayIfNeeded];
        }
    }
    pub(crate) unsafe fn track_frame(&mut self, owner_id: u32, frame: Frame) {
        if crate::mission_control::active() || !crate::companion_motion::is_active(owner_id) {
            return;
        }
        if crate::companion_motion::follow(owner_id) {
            return;
        }
        for (key, decoration) in &mut self.windows {
            if !key
                .window_id
                .is_some_and(crate::companion_motion::is_active)
                || crate::mission_control::active()
            {
                continue;
            }
            if key.window_id == Some(owner_id) {
                decoration.follow_owner(
                    crate::companion_motion::sampled_frame(owner_id).unwrap_or(frame),
                );
            }
        }
    }

    pub(crate) unsafe fn track_live(&mut self) {
        for (key, decoration) in &mut self.windows {
            if crate::mission_control::active()
                || !key
                    .window_id
                    .is_some_and(crate::companion_motion::is_active)
            {
                continue;
            }
            if key
                .window_id
                .is_some_and(|id| crate::companion_motion::follow(id))
            {
                continue;
            }
            if let Some(frame) = key.window_id.and_then(|id| {
                crate::companion_motion::sampled_frame(id)
                    .or_else(|| crate::window_events::live_bounds(id))
            }) {
                decoration.follow_owner(frame);
            }
        }
    }

    pub(crate) unsafe fn reorder_owners(&mut self, owners: &[u32]) {
        if crate::mission_control::active() {
            return;
        }
        for (key, decoration) in &mut self.windows {
            if let Some(owner) = key
                .window_id
                .filter(|id| owners.contains(id) && crate::companion_motion::is_active(*id))
            {
                decoration.order_above(owner);
            }
        }
    }
    pub(crate) unsafe fn sync(
        &mut self,
        specs: Vec<DecorationSpec>,
        config: &AppConfig,
        reorder: bool,
    ) {
        if crate::mission_control::active() {
            self.hide();
            return;
        }
        let specs: Vec<_> = specs.into_iter().filter(|s| s.floating).collect();
        crate::companion_motion::focus(
            specs
                .iter()
                .find(|s| s.focused)
                .and_then(|s| s.owner.window_id),
        );
        let keys: HashSet<_> = specs.iter().map(|s| s.owner.key()).collect();
        self.windows.retain(|key, _| keys.contains(key));
        self.leaving
            .retain(|_, until| *until > std::time::Instant::now());
        for mut spec in specs {
            let Some(owner_id) = spec.owner.window_id else {
                continue;
            };
            spec.focused = crate::companion_motion::is_active(owner_id);
            if self.leaving.contains_key(&owner_id) {
                continue;
            }
            if !spec.focused {
                if let Some(existing) = self.windows.get(&spec.owner.key()) {
                    spec.owner.frame = crate::companion_motion::rendered_frame(owner_id)
                        .or(existing.pending_server_frame.get())
                        .unwrap_or(existing.owner_frame);
                }
            }
            let border = config.decorations.border_width();
            let title_height = if spec.floating
                && !spec.owner.decoration_only
                && config.decorations.floating_titlebar
            {
                Some(config.decorations.title_height())
            } else {
                None
            };
            let bounds = geometry(
                spec.owner.frame,
                title_height,
                border,
                config.decorations.border_overlap(),
                spec.floating,
            );
            let key = spec.owner.key();
            let created = !self.windows.contains_key(&key);
            if created {
                self.next_token = self
                    .next_token
                    .checked_add(1)
                    .expect("decoration token exhausted");
                self.windows.insert(
                    key.clone(),
                    WindowDecoration::new(self.next_token, &spec, bounds),
                );
                eprintln!(
                    "i3osx: decoration owner={} pid={} floating={} title={}",
                    owner_id,
                    key.pid,
                    spec.floating,
                    if spec.owner.decoration_only {
                        "border only"
                    } else {
                        "external"
                    }
                );
            }
            let decoration = self.windows.get_mut(&key).unwrap();
            decoration.update(
                &spec,
                bounds,
                border,
                owner_id,
                created || (reorder && spec.focused),
            );
        }
    }

    pub(crate) fn target(&self, token: u64, tab: usize) -> Option<(WindowKey, bool, bool)> {
        self.windows
            .values()
            .find(|d| d.state.token == token)
            .and_then(|d| {
                d.state.tabs.get(tab).cloned().map(|key| {
                    let active = key == d.state.active;
                    (key, d.floating, active)
                })
            })
    }

    pub(crate) unsafe fn hide(&self) {
        for decoration in self.windows.values() {
            decoration.hide();
        }
    }

    pub(crate) unsafe fn finish_overview_fade(&self) {
        // Server surfaces are already transparent and ordered out. Settle
        // AppKit's visibility flags without discarding the retained registry;
        // exit resets server alpha/transform before normal reconciliation.
        for decoration in self.windows.values() {
            let _: () = msg_send![decoration.ring,orderOut:nil];
            let _: () = msg_send![decoration.panel,orderOut:nil];
        }
    }

    pub(crate) unsafe fn overview_input(&self, hidden: bool) {
        for decoration in self.windows.values() {
            let _: () =
                msg_send![decoration.panel,setIgnoresMouseEvents: if hidden { YES } else { NO }];
        }
    }

    pub(crate) fn clear(&mut self) {
        self.windows.clear();
    }

    pub(crate) fn remove(&mut self, key: &WindowKey) {
        self.windows.remove(key);
    }

    pub(crate) fn window_leaving(&mut self, id: u32) {
        self.windows.retain(|key, _| key.window_id != Some(id));
        self.leaving.insert(
            id,
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
    }

    pub(crate) fn describe(&self) -> Vec<String> {
        self.windows
            .iter()
            .map(|(key, d)| {
                format!(
                    "decoration pid={} window={:?} token={} floating={} tabs={} frame={:?}",
                    key.pid,
                    key.window_id,
                    d.state.token,
                    d.floating,
                    d.state.tabs.len(),
                    d.geometry.outer
                )
            })
            .collect()
    }
}

impl WindowDecoration {
    unsafe fn new(token: u64, spec: &DecorationSpec, geometry: DecorationGeometry) -> Self {
        let ring = make_panel(true);
        let ring_view: id = msg_send![class!(NSView), alloc];
        let ring_view: id = msg_send![ring_view, initWithFrame: NSRect::new(NSPoint::new(0.0,0.0),NSSize::new(1.0,1.0))];
        let _: () = msg_send![ring_view, setWantsLayer: YES];
        let _: () = msg_send![ring, setContentView: ring_view];
        let panel = make_panel(false);
        let view: id = msg_send![title_view_class(), alloc];
        let view: id =
            msg_send![view, initWithFrame: NSRect::new(NSPoint::new(0.0,0.0),NSSize::new(1.0,1.0))];
        let state = Box::new(TitleState {
            token,
            tabs: spec.tabs.clone(),
            active: spec.owner.key(),
            focused: spec.focused,
            height: 22.0,
        });
        (*view).set_ivar("decorationState", &*state as *const TitleState as usize);
        let _: () = msg_send![panel, setContentView: view];
        Self {
            ring,
            ring_view,
            panel,
            view,
            state,
            geometry,
            floating: spec.floating,
            configured: false,
            border_width: 0.0,
            owner_frame: spec.owner.frame,
            motion_owner: None,
            pending_server_frame: std::cell::Cell::new(None),
        }
    }

    unsafe fn update(
        &mut self,
        spec: &DecorationSpec,
        geometry: DecorationGeometry,
        border: f64,
        owner: u32,
        reorder: bool,
    ) {
        // Drawing or a focus change must not stop the server writer, reconcile
        // an old AppKit origin, and then register an already stale snapshot.
        // Translation belongs entirely to the motion path while sizes match.
        if self.configured
            && self.motion_owner == Some(owner)
            && self.border_width == border
            && same_surface_sizes(self.geometry, geometry)
            && crate::companion_motion::rendered_frame(owner).is_some()
        {
            let changed = self.state.focused != spec.focused
                || self.state.active != spec.owner.key()
                || self.state.tabs.len() != spec.tabs.len()
                || self
                    .state
                    .tabs
                    .iter()
                    .zip(&spec.tabs)
                    .any(|(a, b)| a != b || a.title != b.title);
            if changed {
                let _updates = CompanionFrameUpdate::new();
                self.state.focused = spec.focused;
                self.state.active = spec.owner.key();
                self.state.tabs = spec.tabs.clone();
                let layer: id = msg_send![self.ring_view, layer];
                let color: id = msg_send![
                    if spec.focused {
                        i3_focused_border()
                    } else {
                        i3_unfocused_border()
                    },
                    CGColor
                ];
                let _: () = msg_send![layer, setBorderColor: color];
                let _: () = msg_send![self.view, setNeedsDisplay: YES];
                let _: () = msg_send![self.view, displayIfNeeded];
            }
            if reorder {
                crate::companion_motion::reorder(owner);
            }
            crate::companion_motion::follow(owner);
            return;
        }
        // Stop the callback-thread path before AppKit changes size, visibility or
        // appearance. Re-register only after its cached frames are reconciled.
        self.suspend_motion();
        let pending = self.pending_server_frame.take();
        let first = !self.configured || pending.is_some();
        let outer_changed = first || frame_needs_update(self.geometry.outer, geometry.outer);
        let title_geometry_changed = first
            || match (self.geometry.title, geometry.title) {
                (Some(a), Some(b)) => frame_needs_update(a, b),
                (None, None) => false,
                _ => true,
            };
        let style_changed =
            first || self.state.focused != spec.focused || self.border_width != border;
        let title_changed = style_changed
            || self.state.active != spec.owner.key()
            || self.state.tabs.len() != spec.tabs.len()
            || self
                .state
                .tabs
                .iter()
                .zip(&spec.tabs)
                .any(|(a, b)| a != b || a.title != b.title);
        let updates =
            (outer_changed || title_geometry_changed || style_changed || title_changed || reorder)
                .then(|| CompanionFrameUpdate::new());
        if let Some(frame) = pending {
            self.reconcile_server_frame(frame);
        }
        self.geometry = geometry;
        self.owner_frame = spec.owner.frame;
        self.floating = spec.floating;
        self.state.tabs = spec.tabs.clone();
        self.state.active = spec.owner.key();
        self.state.focused = spec.focused;
        if outer_changed {
            let _: () =
                msg_send![self.ring, setFrame: ns_rect_from_ax_frame(geometry.outer) display: NO];
        }
        if style_changed {
            let layer: id = msg_send![self.ring_view, layer];
            let color: id = msg_send![
                if spec.focused {
                    i3_focused_border()
                } else {
                    i3_unfocused_border()
                },
                CGColor
            ];
            let _: () = msg_send![layer, setBorderColor: color];
            let _: () = msg_send![layer, setBorderWidth: border];
            let _: () = msg_send![layer, setCornerRadius: 0.0_f64];
        }
        if border > 0.0 && reorder {
            let _: () = msg_send![self.ring, orderWindow: 1_i64 relativeTo: owner as i64];
        } else if border == 0.0 {
            let _: () = msg_send![self.ring, orderOut: nil];
        }
        if let Some(title) = geometry.title {
            self.state.height = title.height;
            if title_geometry_changed {
                let _: () =
                    msg_send![self.panel, setFrame: ns_rect_from_ax_frame(title) display: NO];
            }
            if title_changed || title_geometry_changed {
                let _: () = msg_send![self.view, setNeedsDisplay: YES];
            }
            if reorder {
                let _: () = msg_send![self.panel, orderWindow: 1_i64 relativeTo: owner as i64];
            }
        } else {
            let _: () = msg_send![self.panel, orderOut: nil];
        }
        self.configured = true;
        self.border_width = border;
        drop(updates);
        self.resume_motion(owner);
    }

    unsafe fn hide(&self) {
        if crate::mission_control::active()
            && self.motion_owner.is_some_and(|owner| {
                let ring: i64 = msg_send![self.ring, windowNumber];
                crate::companion_motion::retained_for_overview(owner, ring as u32)
            })
        {
            return;
        }
        self.suspend_motion();
        let ring: i64 = msg_send![self.ring, windowNumber];
        crate::companion_motion::forget_resting_stack(ring as u32);
        let _: () = msg_send![self.ring, orderOut: nil];
        let _: () = msg_send![self.panel, orderOut: nil];
    }

    unsafe fn order_above(&mut self, owner: u32) {
        self.suspend_motion();
        let pending = self.pending_server_frame.take();
        let updates = CompanionFrameUpdate::new();
        if let Some(frame) = pending {
            self.reconcile_server_frame(frame);
            self.geometry = follow_geometry(self.geometry, self.owner_frame, frame);
            self.owner_frame = frame;
        }
        if self.border_width > 0.0 {
            let _: () = msg_send![self.ring, orderWindow: 1_i64 relativeTo: owner as i64];
        }
        if self.geometry.title.is_some() {
            let _: () = msg_send![self.panel, orderWindow: 1_i64 relativeTo: owner as i64];
        }
        drop(updates);
        self.resume_motion(owner);
    }

    unsafe fn follow_owner(&mut self, frame: Frame) -> bool {
        if !decoration_frame_changed(self.owner_frame, frame) {
            return false;
        }
        self.suspend_motion();
        let bounds = follow_geometry(self.geometry, self.owner_frame, frame);
        let resize = (frame.width - self.owner_frame.width).abs() > 0.01
            || (frame.height - self.owner_frame.height).abs() > 0.01;
        // Present both companions together. In particular, a layer-backed ring
        // must not ease towards its new size while the owner's frame moves now.
        // No AX calls, discovery or drawing of foreign windows inside this scope.
        let updates = CompanionFrameUpdate::new();
        if let Some(frame) = self.pending_server_frame.take() {
            self.reconcile_server_frame(frame);
        }
        move_panel(self.ring, bounds.outer, resize);
        if let Some(title) = bounds.title {
            move_panel(self.panel, title, resize);
        }
        self.geometry = bounds;
        self.owner_frame = frame;
        drop(updates);
        if let Some(owner) = self.motion_owner {
            self.resume_motion(owner);
        }
        true
    }

    unsafe fn suspend_motion(&self) {
        if let Some(owner) = self.motion_owner {
            let ring: i64 = msg_send![self.ring, windowNumber];
            if let Some(frame) = crate::companion_motion::remove(owner, ring as u32) {
                self.pending_server_frame.set(Some(frame));
            }
        }
    }

    unsafe fn reconcile_server_frame(&self, frame: Frame) {
        // AppKit's cached origins stayed idle while WindowServer moved these
        // panels. Seed them with the last actual position before applying a new
        // target, including when that target equals the old cached origin.
        let actual = follow_geometry(self.geometry, self.owner_frame, frame);
        move_panel(self.ring, actual.outer, false);
        if let Some(title) = actual.title {
            move_panel(self.panel, title, false);
        }
    }

    unsafe fn resume_motion(&mut self, owner: u32) {
        if owner == 0 {
            return;
        }
        self.motion_owner = Some(owner);
        let ring: i64 = msg_send![self.ring, windowNumber];
        let title_id: i64 = msg_send![self.panel, windowNumber];
        if ring <= 0 || title_id <= 0 {
            return;
        }
        let surface = |id, frame: Frame| crate::companion_motion::Surface {
            id,
            dx: frame.x - self.owner_frame.x,
            dy: frame.y - self.owner_frame.y,
        };
        crate::companion_motion::register(
            owner,
            self.owner_frame,
            surface(ring as u32, self.geometry.outer),
            self.geometry.title.map(|f| surface(title_id as u32, f)),
            self.border_width > 0.0,
        );
    }
}

fn same_surface_sizes(a: DecorationGeometry, b: DecorationGeometry) -> bool {
    let same = |a: Frame, b: Frame| {
        (a.width - b.width).abs() <= 0.01 && (a.height - b.height).abs() <= 0.01
    };
    same(a.outer, b.outer)
        && match (a.title, b.title) {
            (Some(a), Some(b)) => same(a, b),
            (None, None) => true,
            _ => false,
        }
}

struct CompanionFrameUpdate {
    _server: WindowServerUpdateGuard,
}

impl CompanionFrameUpdate {
    unsafe fn new() -> Self {
        let server = WindowServerUpdateGuard::new();
        let _: () = msg_send![class!(CATransaction), begin];
        let _: () = msg_send![class!(CATransaction), setDisableActions: YES];
        Self { _server: server }
    }
}

impl Drop for CompanionFrameUpdate {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![class!(CATransaction), commit];
            let _: () = msg_send![class!(CATransaction), flush];
        }
        // Re-enable WindowServer presentation only after the layer changes commit.
    }
}

unsafe fn move_panel(panel: id, frame: Frame, resize: bool) {
    let rect = ns_rect_from_ax_frame(frame);
    if resize {
        let _: () = msg_send![panel, setFrame: rect display: NO];
    } else {
        // Moving doesn't need AppKit's resizing/layout path or a title redraw.
        let _: () = msg_send![panel, setFrameOrigin: rect.origin];
    }
}

fn decoration_frame_changed(a: Frame, b: Frame) -> bool {
    [
        (a.x, b.x),
        (a.y, b.y),
        (a.width, b.width),
        (a.height, b.height),
    ]
    .iter()
    .any(|(a, b)| (a - b).abs() > 0.01)
}

fn follow_geometry(geometry: DecorationGeometry, old: Frame, new: Frame) -> DecorationGeometry {
    let (dx, dy, dw, dh) = (
        new.x - old.x,
        new.y - old.y,
        new.width - old.width,
        new.height - old.height,
    );
    DecorationGeometry {
        outer: Frame {
            x: geometry.outer.x + dx,
            y: geometry.outer.y + dy,
            width: geometry.outer.width + dw,
            height: geometry.outer.height + dh,
        },
        title: geometry.title.map(|t| Frame {
            x: t.x + dx,
            y: t.y + dy,
            width: t.width + dw,
            ..t
        }),
    }
}

impl Drop for WindowDecoration {
    fn drop(&mut self) {
        unsafe {
            // Destruction must bypass overview retention before panel IDs can
            // disappear or be reused. The fade never keeps a dead surface.
            self.suspend_motion();
            self.hide();
            let _: () = msg_send![self.ring, release];
            let _: () = msg_send![self.panel, release];
            let _: () = msg_send![self.ring_view, release];
            let _: () = msg_send![self.view, release];
        }
    }
}

/// Infrequent focus/lifecycle transition only. Keep AppKit's cached panel level
/// aligned when leaving the high drag band; translation never calls AppKit.
pub(crate) unsafe fn set_resting_levels(ring: u32, title: Option<u32>, level: i64) -> bool {
    if libc::pthread_main_np() == 0 {
        return false;
    }
    let app: id = msg_send![class!(NSApplication), sharedApplication];
    for number in Some(ring).into_iter().chain(title) {
        let panel: id = msg_send![app, windowWithWindowNumber: number as i64];
        if panel == nil {
            return false;
        }
        let _: () = msg_send![panel, setLevel: level];
    }
    true
}

pub(crate) unsafe fn order_resting_panels(owner: u32, ring: Option<u32>, title: Option<u32>) {
    let app: id = msg_send![class!(NSApplication), sharedApplication];
    let mut above = owner;
    for number in title.into_iter().chain(ring) {
        let panel: id = msg_send![app, windowWithWindowNumber: number as i64];
        if panel != nil {
            let _: () = msg_send![panel, orderWindow: 1_i64 relativeTo: above as i64];
            above = number;
        }
    }
}

unsafe fn make_panel(mouse_transparent: bool) -> id {
    make_window(mouse_transparent, false)
}

unsafe fn make_window(mouse_transparent: bool, client: bool) -> id {
    let window_class = if client {
        class!(NSWindow)
    } else {
        class!(NSPanel)
    };
    let style = if client {
        NS_WINDOW_STYLE_MASK_BORDERLESS
    } else {
        NS_WINDOW_STYLE_MASK_BORDERLESS | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
    };
    let panel: id = msg_send![window_class, alloc];
    let panel: id = msg_send![panel, initWithContentRect: NSRect::new(NSPoint::new(0.0,0.0),NSSize::new(1.0,1.0)) styleMask: style backing: NS_BACKING_STORE_BUFFERED defer: NO];
    let clear: id = msg_send![class!(NSColor), clearColor];
    let _: () = msg_send![panel, setOpaque: NO];
    let _: () = msg_send![panel, setBackgroundColor: clear];
    let _: () = msg_send![panel, setHasShadow: NO];
    let _: () = msg_send![panel, setIgnoresMouseEvents: if mouse_transparent { YES } else { NO }];
    let _: () = msg_send![panel, setHidesOnDeactivate: NO];
    let _: () = msg_send![panel, setReleasedWhenClosed: NO];
    let _: () = msg_send![panel, setCollectionBehavior: tab_panel_collection_behavior()];
    let _: () = msg_send![panel, setAnimationBehavior: 2_i64]; // none
    let _: () = msg_send![panel, setAccessibilityElement: NO];
    let _: () = msg_send![panel, setLevel: NS_DECORATION_WINDOW_LEVEL];
    panel
}

unsafe fn state(view: &Object) -> &TitleState {
    &*(*view.get_ivar::<usize>("decorationState") as *const TitleState)
}

extern "C" fn draw_title(view: &Object, _: Sel, _: NSRect) {
    unsafe {
        let state = state(view);
        let bounds: NSRect = msg_send![view, bounds];
        let count = state.tabs.len().max(1);
        for (index, key) in state.tabs.iter().enumerate() {
            let focused = state.focused && *key == state.active;
            let background = if focused {
                i3_focused_background()
            } else {
                i3_unfocused_background()
            };
            let text = if focused {
                i3_focused_text()
            } else {
                i3_unfocused_text()
            };
            let border = if focused {
                i3_focused_border()
            } else {
                i3_unfocused_border()
            };
            let x = (bounds.size.width * index as f64 / count as f64).round();
            let end = (bounds.size.width * (index + 1) as f64 / count as f64).round();
            let rect = NSRect::new(
                NSPoint::new(x, 0.0),
                NSSize::new(end - x, bounds.size.height),
            );
            let _: () = msg_send![background, setFill];
            let _: () = msg_send![class!(NSBezierPath), fillRect: rect];
            let _: () = msg_send![border, setStroke];
            let path: id = msg_send![class!(NSBezierPath), bezierPathWithRect: NSRect::new(NSPoint::new(x+0.5,0.5),NSSize::new((end-x-1.0).max(0.0),(bounds.size.height-1.0).max(0.0)))];
            let _: () = msg_send![path, setLineWidth: 1.0_f64];
            let _: () = msg_send![path, stroke];
            let attrs: id = msg_send![class!(NSMutableDictionary), dictionary];
            for (name, value) in [("NSFont", tab_title_font()), ("NSColor", text)] {
                let attr = NSString::alloc(nil).init_str(name);
                let _: () = msg_send![attrs, setObject: value forKey: attr];
                let _: () = msg_send![attr, release];
            }
            let paragraph: id = msg_send![class!(NSMutableParagraphStyle), new];
            let _: () = msg_send![paragraph, setLineBreakMode: 4_u64]; // truncate tail
            let attr = NSString::alloc(nil).init_str("NSParagraphStyle");
            let _: () = msg_send![attrs, setObject: paragraph forKey: attr];
            let _: () = msg_send![attr, release];
            let _: () = msg_send![paragraph, release];
            let title = NSString::alloc(nil).init_str(&key.title);
            let text_rect = NSRect::new(
                NSPoint::new(x + 4.0, (bounds.size.height - 15.0) / 2.0),
                NSSize::new((end - x - 8.0).max(0.0), 16.0),
            );
            let _: () = msg_send![title, drawInRect: text_rect withAttributes: attrs];
            let _: () = msg_send![title, release];
        }
    }
}

extern "C" fn accepts_first_mouse(_: &Object, _: Sel, _: id) -> cocoa::base::BOOL {
    YES
}
extern "C" fn flipped(_: &Object, _: Sel) -> cocoa::base::BOOL {
    YES
}

extern "C" fn title_down(view: &Object, _: Sel, event: id) {
    unsafe {
        let state = state(view);
        let location: NSPoint = msg_send![event, locationInWindow];
        let bounds: NSRect = msg_send![view, bounds];
        let index = tab_at(location.x, bounds.size.width, state.tabs.len());
        let token = state.token;
        if let Some(cursor) = event_cursor_position_ax(event) {
            crate::events::with_manager(|m| m.begin_decoration_drag(token, index, cursor, false));
        }
    }
}

extern "C" fn title_right_down(view: &Object, _: Sel, event: id) {
    unsafe {
        let state = state(view);
        let token = state.token;
        if let Some(cursor) = event_cursor_position_ax(event) {
            let index = state
                .tabs
                .iter()
                .position(|key| *key == state.active)
                .unwrap_or(0);
            crate::events::with_manager(|m| m.begin_decoration_drag(token, index, cursor, true));
        }
    }
}

extern "C" fn title_drag(_: &Object, _: Sel, _: id) {
    // The AX writer samples the current pointer independently. Replaying
    // queued mouseDragged coordinates here would pull a loaded app backwards.
}

extern "C" fn title_up(_: &Object, _: Sel, _: id) {
    unsafe {
        crate::events::with_manager(|m| m.end_decoration_drag());
        crate::events::schedule_refresh_next_run_loop();
    }
}

fn tab_at(x: f64, width: f64, count: usize) -> usize {
    if count == 0 || width <= 0.0 {
        return 0;
    }
    ((x.max(0.0) / width * count as f64).floor() as usize).min(count - 1)
}

unsafe fn title_view_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut decl = ClassDecl::new("I3OsxWindowTitleView", class!(NSView)).unwrap();
        decl.add_ivar::<usize>("decorationState");
        decl.add_method(
            sel!(drawRect:),
            draw_title as extern "C" fn(&Object, Sel, NSRect),
        );
        decl.add_method(
            sel!(acceptsFirstMouse:),
            accepts_first_mouse as extern "C" fn(&Object, Sel, id) -> cocoa::base::BOOL,
        );
        decl.add_method(
            sel!(isFlipped),
            flipped as extern "C" fn(&Object, Sel) -> cocoa::base::BOOL,
        );
        decl.add_method(
            sel!(mouseDown:),
            title_down as extern "C" fn(&Object, Sel, id),
        );
        decl.add_method(
            sel!(rightMouseDown:),
            title_right_down as extern "C" fn(&Object, Sel, id),
        );
        decl.add_method(
            sel!(mouseDragged:),
            title_drag as extern "C" fn(&Object, Sel, id),
        );
        decl.add_method(
            sel!(rightMouseDragged:),
            title_drag as extern "C" fn(&Object, Sel, id),
        );
        decl.add_method(sel!(mouseUp:), title_up as extern "C" fn(&Object, Sel, id));
        decl.add_method(
            sel!(rightMouseUp:),
            title_up as extern "C" fn(&Object, Sel, id),
        );
        decl.register()
    })
}

struct MoveRequest {
    element: usize,
    window_id: Option<u32>,
    target: Frame,
    gesture: Option<Arc<DragGesture>>,
    live_pointer: bool,
}
impl Drop for MoveRequest {
    fn drop(&mut self) {
        unsafe {
            CFRelease(self.element as CFTypeRef);
        }
    }
}

struct DragGesture {
    element: usize,
    window_id: Option<u32>,
    origin: Frame,
    anchor: (f64, f64),
    resize: bool,
    cancelled: AtomicBool,
}

impl DragGesture {
    fn target(&self, cursor: (f64, f64)) -> Frame {
        let delta = (cursor.0 - self.anchor.0, cursor.1 - self.anchor.1);
        if self.resize {
            Frame {
                width: (self.origin.width + delta.0).max(220.0),
                height: (self.origin.height + delta.1).max(140.0),
                ..self.origin
            }
        } else {
            Frame {
                x: self.origin.x + delta.0,
                y: self.origin.y + delta.1,
                ..self.origin
            }
        }
    }

    unsafe fn request(self: &Arc<Self>, cursor: (f64, f64), live_pointer: bool) -> MoveRequest {
        CFRetain(self.element as CFTypeRef);
        MoveRequest {
            element: self.element,
            window_id: self.window_id,
            target: self.target(cursor),
            gesture: Some(self.clone()),
            live_pointer,
        }
    }
}

impl Drop for DragGesture {
    fn drop(&mut self) {
        unsafe { CFRelease(self.element as CFTypeRef) }
    }
}

#[derive(Default)]
struct PendingMove {
    requests: HashMap<usize, MoveRequest>,
    order: std::collections::VecDeque<usize>,
    stop: bool,
    gesture: Option<Arc<DragGesture>>,
    last_gesture: Option<std::sync::Weak<DragGesture>>,
}

impl PendingMove {
    fn cancel_gestures(&mut self) {
        if let Some(gesture) = self.last_gesture.take().and_then(|g| g.upgrade()) {
            gesture.cancelled.store(true, Ordering::Release);
        }
        for gesture in self
            .gesture
            .iter()
            .chain(self.requests.values().filter_map(|r| r.gesture.as_ref()))
        {
            gesture.cancelled.store(true, Ordering::Release);
        }
        self.gesture = None;
    }
}

/// Single pending write: a slow AX application cannot build an unbounded drag queue.
pub(crate) struct GeometryWorker {
    shared: Arc<(Mutex<PendingMove>, Condvar)>,
}
impl GeometryWorker {
    pub(crate) fn new() -> Self {
        let shared = Arc::new((Mutex::new(PendingMove::default()), Condvar::new()));
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("i3osx-floating-geometry".into())
            .spawn(move || {
                unsafe {
                    let result = libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                        0,
                    );
                    if result != 0 {
                        eprintln!("i3osx: could not set floating geometry thread QoS ({result})");
                    }
                }
                // This guard lives on the AX writer thread and is restored on
                // release, cancellation, replacement, overview entry or exit.
                let mut suppression: Option<(Arc<DragGesture>, EnhancedUserInterfaceSuppression)> =
                    None;
                loop {
                    let started = std::time::Instant::now();
                    let mut request = {
                        let (lock, ready) = &*worker;
                        let mut pending = lock.lock().unwrap();
                        while pending.requests.is_empty()
                            && pending.gesture.is_none()
                            && !pending.stop
                        {
                            // Restoring AX state may cross a process boundary;
                            // never hold the queue lock while doing it.
                            drop(pending);
                            drop(suppression.take());
                            pending = lock.lock().unwrap();
                            if !pending.requests.is_empty()
                                || pending.gesture.is_some()
                                || pending.stop
                            {
                                break;
                            }
                            pending = ready.wait(pending).unwrap();
                        }
                        if pending.stop {
                            break;
                        }
                        if let Some(element) = pending.order.pop_front() {
                            pending.requests.remove(&element).unwrap()
                        } else {
                            let gesture = pending.gesture.as_ref().unwrap().clone();
                            if crate::mission_control::active() {
                                pending.cancel_gestures();
                                continue;
                            }
                            let live_pointer = unsafe { mouse_buttons_down() };
                            if !live_pointer {
                                pending.gesture = None;
                            }
                            drop(pending);
                            let Some(cursor) = (unsafe { current_cursor_position_ax() }) else {
                                continue;
                            };
                            unsafe { gesture.request(cursor, live_pointer) }
                        }
                    };
                    unsafe {
                        let _pool = AutoreleasePoolGuard::new();
                        if crate::mission_control::active() {
                            suppression = None;
                            continue;
                        }
                        if let Some(gesture) = &request.gesture {
                            if gesture.cancelled.load(Ordering::Acquire) {
                                continue;
                            }
                            if suppression
                                .as_ref()
                                .is_none_or(|(old, _)| !Arc::ptr_eq(old, gesture))
                            {
                                drop(suppression.take());
                                suppression = Some((
                                    gesture.clone(),
                                    EnhancedUserInterfaceSuppression::for_window(
                                        request.element as AXUIElementRef,
                                    ),
                                ));
                            }
                        } else {
                            suppression = None;
                        }
                        if let Some(gesture) = &request.gesture {
                            if gesture.cancelled.load(Ordering::Acquire)
                                || crate::mission_control::active()
                            {
                                suppression = None;
                                continue;
                            }
                            // Initial AX setup can be slow. Refresh the target
                            // after setup instead of writing the earlier sample.
                            if request.live_pointer
                                && let Some(cursor) = current_cursor_position_ax()
                            {
                                request.target = gesture.target(cursor);
                            }
                        }
                        if let Some(current) = request
                            .window_id
                            .and_then(|id| crate::window_events::live_bounds(id))
                        {
                            // Dragging needs a write, not two cross-process AX
                            // frame reads before every write. Keep AX fallback
                            // for owners without a usable WindowServer identity.
                            if request.gesture.is_some() {
                                let _ = set_ax_frame_during_gesture(
                                    request.element as AXUIElementRef,
                                    current,
                                    request.target,
                                );
                            } else {
                                let _ = set_ax_frame_from_current(
                                    request.element as AXUIElementRef,
                                    current,
                                    request.target,
                                );
                            }
                        } else {
                            if request.gesture.is_some() {
                                if let Some(current) = ax_frame(request.element as AXUIElementRef) {
                                    let _ = set_ax_frame_during_gesture(
                                        request.element as AXUIElementRef,
                                        current,
                                        request.target,
                                    );
                                }
                            } else {
                                let _ =
                                    set_ax_frame(request.element as AXUIElementRef, request.target);
                            }
                        }
                        // Follow the confirmed server position on this thread,
                        // without queuing another main-thread geometry read.
                        let handled = request
                            .window_id
                            .is_some_and(|owner| crate::companion_motion::notified_motion(owner));
                        if !handled || !mouse_buttons_down() {
                            dispatch_async_f(
                                dispatch_get_main_queue(),
                                request.window_id.unwrap_or(0) as usize as *mut libc::c_void,
                                geometry_committed,
                            );
                        }
                    }
                    if request.gesture.is_some() {
                        // Sample the live pointer, never a backlog of NSEvents.
                        let (lock, ready) = &*worker;
                        let pending = lock.lock().unwrap();
                        if pending
                            .gesture
                            .as_ref()
                            .zip(request.gesture.as_ref())
                            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
                            && pending.requests.is_empty()
                            && !pending.stop
                        {
                            drop(
                                ready
                                    .wait_timeout(
                                        pending,
                                        crate::companion_motion::ACTIVE_SAMPLE_PERIOD
                                            .saturating_sub(started.elapsed()),
                                    )
                                    .unwrap(),
                            );
                        }
                    }
                }
            })
            .expect("floating geometry worker");
        Self { shared }
    }
    pub(crate) unsafe fn submit(
        &self,
        element: AXUIElementRef,
        window_id: Option<u32>,
        target: Frame,
    ) {
        CFRetain(element as CFTypeRef);
        let (lock, ready) = &*self.shared;
        let mut pending = lock.lock().unwrap();
        let key = element as usize;
        if !pending.requests.contains_key(&key) {
            pending.order.push_back(key);
        }
        pending.requests.insert(
            key,
            MoveRequest {
                element: element as usize,
                window_id,
                target,
                gesture: None,
                live_pointer: false,
            },
        );
        ready.notify_one();
    }

    pub(crate) unsafe fn begin_drag(
        &self,
        element: AXUIElementRef,
        window_id: Option<u32>,
        origin: Frame,
        anchor: (f64, f64),
        resize: bool,
    ) {
        CFRetain(element as CFTypeRef);
        let (lock, ready) = &*self.shared;
        let mut pending = lock.lock().unwrap();
        pending.requests.remove(&(element as usize));
        pending.order.retain(|key| *key != element as usize);
        pending.cancel_gestures();
        let gesture = Arc::new(DragGesture {
            element: element as usize,
            window_id,
            origin,
            anchor,
            resize,
            cancelled: AtomicBool::new(false),
        });
        pending.last_gesture = Some(Arc::downgrade(&gesture));
        pending.gesture = Some(gesture);
        ready.notify_one();
    }

    pub(crate) fn end_drag(&self) {
        let (lock, ready) = &*self.shared;
        let mut pending = lock.lock().unwrap();
        if let Some(gesture) = pending.gesture.take() {
            if let Some(cursor) = unsafe { current_cursor_position_ax() } {
                let key = gesture.element;
                if !pending.requests.contains_key(&key) {
                    pending.order.push_back(key);
                }
                pending
                    .requests
                    .insert(key, unsafe { gesture.request(cursor, false) });
            }
        }
        ready.notify_one();
    }

    pub(crate) fn cancel_pending(&self) {
        let mut pending = self.shared.0.lock().unwrap();
        pending.cancel_gestures();
        pending.requests.clear();
        pending.order.clear();
        pending.gesture = None;
        self.shared.1.notify_one();
    }
}
impl Drop for GeometryWorker {
    fn drop(&mut self) {
        let (lock, ready) = &*self.shared;
        let mut pending = lock.lock().unwrap();
        pending.stop = true;
        pending.cancel_gestures();
        pending.requests.clear();
        pending.order.clear();
        pending.gesture = None;
        ready.notify_one();
    }
}

unsafe fn mouse_buttons_down() -> bool {
    unsafe extern "C" {
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    }
    CGEventSourceButtonState(0, 0) || CGEventSourceButtonState(0, 1)
}

unsafe extern "C" {
    static _dispatch_main_q: libc::c_void;
    fn dispatch_async_f(
        queue: *mut libc::c_void,
        context: *mut libc::c_void,
        work: extern "C" fn(*mut libc::c_void),
    );
}

unsafe fn dispatch_get_main_queue() -> *mut libc::c_void {
    ptr::addr_of!(_dispatch_main_q).cast_mut()
}

extern "C" fn geometry_committed(context: *mut libc::c_void) {
    unsafe {
        let owner = context as usize as u32;
        if owner != 0 {
            crate::events::with_manager(|manager| manager.track_decoration_owner(owner));
        }
        let buttons: u64 = msg_send![class!(NSEvent), pressedMouseButtons];
        if buttons & 3 == 0 {
            crate::events::schedule_refresh_next_run_loop();
        }
    }
}

/// Draw the actual title implementation into an offscreen bitmap. No owner frame,
/// focus, preference, panel ordering, or on-screen input is changed by this probe.
/// Also exercise move/resize on these hidden companion panels, never their owner.
pub(crate) unsafe fn smoke_render(owner: &ManagedWindow) -> Result<(), String> {
    let spec = DecorationSpec {
        owner: owner.clone(),
        floating: true,
        tabs: vec![owner.key()],
        focused: true,
    };
    let bounds = geometry(owner.frame, Some(22.0), 2.0, 0.0, true);
    let mut decoration = WindowDecoration::new(1, &spec, bounds);
    let supports_ordering: cocoa::base::BOOL =
        msg_send![decoration.panel, respondsToSelector: sel!(orderWindow:relativeTo:)];
    if supports_ordering == NO {
        return Err("owner-relative NSPanel ordering selector unavailable".into());
    }
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 22.0));
    let _: () = msg_send![decoration.panel, setContentSize: rect.size];
    let _: () = msg_send![decoration.view, setFrame: rect];
    let bitmap: id = msg_send![decoration.view, bitmapImageRepForCachingDisplayInRect: rect];
    if bitmap == nil {
        return Err("offscreen title bitmap unavailable".into());
    }
    let _: () = msg_send![decoration.view, cacheDisplayInRect: rect toBitmapImageRep: bitmap];
    let color: id = msg_send![bitmap, colorAtX: 200_i64 y: 3_i64];
    if color == nil {
        return Err("offscreen title pixel unavailable".into());
    }
    let alpha: f64 = msg_send![color, alphaComponent];
    if alpha < 0.95 {
        return Err(format!(
            "offscreen title did not draw an opaque background (alpha={alpha})"
        ));
    }
    decoration.update(&spec, bounds, 2.0, 0, false);
    for step in 1..=32 {
        let frame = Frame {
            x: owner.frame.x + step as f64 * 0.5,
            y: owner.frame.y - step as f64,
            width: owner.frame.width + if step > 16 { 20.0 } else { 0.0 },
            ..owner.frame
        };
        if !decoration.follow_owner(frame) {
            return Err("hidden companion did not accept a changed owner frame".into());
        }
        let expected = geometry(frame, Some(22.0), 2.0, 0.0, true);
        for (panel, frame) in [
            (decoration.ring, expected.outer),
            (decoration.panel, expected.title.unwrap()),
        ] {
            let actual: NSRect = msg_send![panel, frame];
            let expected = ns_rect_from_ax_frame(frame);
            if [
                (actual.origin.x, expected.origin.x),
                (actual.origin.y, expected.origin.y),
                (actual.size.width, expected.size.width),
                (actual.size.height, expected.size.height),
            ]
            .iter()
            .any(|(a, b)| (a - b).abs() > 0.51)
            {
                return Err("hidden companion move/resize geometry diverged".into());
            }
        }
    }
    // Replay click -> drag -> release -> stale cached paint -> fresh native
    // confirmation against the actual hidden layer, without native input/focus.
    let mut key = owner.key();
    key.window_id = Some(u32::MAX - 20);
    let mut decorations = Decorations::default();
    decorations.windows.insert(key.clone(), decoration);
    let mut auxiliary = owner.clone();
    auxiliary.window_id = Some(u32::MAX - 21);
    auxiliary.decoration_only = true;
    let auxiliary_key = auxiliary.key();
    let auxiliary_spec = DecorationSpec {
        tabs: vec![auxiliary_key.clone()],
        owner: auxiliary,
        floating: true,
        focused: false,
    };
    let auxiliary_bounds = geometry(owner.frame, None, 2.0, 0.0, true);
    let mut auxiliary_decoration = WindowDecoration::new(2, &auxiliary_spec, auxiliary_bounds);
    auxiliary_decoration.update(&auxiliary_spec, auxiliary_bounds, 2.0, 0, false);
    decorations
        .windows
        .insert(auxiliary_key.clone(), auxiliary_decoration);
    crate::companion_motion::confirm_native_focus(None);
    for phase in 0..9 {
        match phase {
            1 => crate::companion_motion::interact(key.window_id),
            2 => {
                crate::companion_motion::release_interaction();
                crate::companion_motion::focus(None);
            }
            3 => crate::companion_motion::confirm_native_focus(auxiliary_key.window_id),
            4 => crate::companion_motion::confirm_native_focus(None),
            5 => crate::companion_motion::interact(key.window_id),
            6 => {
                crate::companion_motion::invalidate_focus();
                crate::companion_motion::release_interaction();
                crate::companion_motion::focus(key.window_id);
            }
            7 => crate::companion_motion::confirm_native_focus(auxiliary_key.window_id),
            8 => crate::companion_motion::confirm_native_focus(None),
            _ => {}
        }
        decorations.sync_focus();
        for (window_key, decoration) in &decorations.windows {
            let focused = if *window_key == auxiliary_key {
                matches!(phase, 3 | 7)
            } else {
                matches!(phase, 1 | 2 | 5)
            };
            let expected = if focused {
                i3_focused_border()
            } else {
                i3_unfocused_border()
            };
            let layer: id = msg_send![decoration.ring_view, layer];
            let cg_color: id = msg_send![layer, borderColor];
            let actual: id = msg_send![class!(NSColor), colorWithCGColor: cg_color];
            let actual_rgb: [f64; 3] = [
                msg_send![actual, redComponent],
                msg_send![actual, greenComponent],
                msg_send![actual, blueComponent],
            ];
            let expected_rgb: [f64; 3] = [
                msg_send![expected, redComponent],
                msg_send![expected, greenComponent],
                msg_send![expected, blueComponent],
            ];
            if decoration.state.focused != focused
                || actual_rgb
                    .into_iter()
                    .zip(expected_rgb)
                    .any(|(a, b)| (a - b).abs() > 0.01)
            {
                return Err(format!(
                    "hidden pointer-focus style diverged at phase {phase}"
                ));
            }
        }
        let auxiliary = &decorations.windows[&auxiliary_key];
        let visible: cocoa::base::BOOL = msg_send![auxiliary.panel, isVisible];
        if auxiliary.geometry.title.is_some() || visible != NO {
            return Err("border-only focus check added a visible auxiliary title".into());
        }
    }
    Ok(())
}

/// Empty transparent, input-transparent panels are never key or activated.
/// The worker checks server positions through 64 direction changes and handoff.
pub(crate) unsafe fn smoke_server_motion(owner: &ManagedWindow) -> Result<(), String> {
    let screens = screen_infos();
    let base = Frame {
        x: screens[0].frame.x + 60.0,
        y: screens[0].frame.y + 100.0,
        width: 400.0,
        height: 300.0,
    };
    let mut owner = owner.clone();
    owner.frame = base;
    owner.window_id = None;
    let spec = DecorationSpec {
        tabs: vec![owner.key()],
        owner,
        floating: true,
        focused: true,
    };
    let bounds = geometry(base, Some(22.0), 2.0, 0.0, true);
    let mut decoration = WindowDecoration::new(1, &spec, bounds);
    decoration.update(&spec, bounds, 2.0, 0, false);
    // Off-display WindowServer movement is not reliably observable on this OS.
    // Keep the actual AppKit panels inside the display but hide all their
    // drawing, retaining clear backgrounds and no shadows or input handling.
    let _: () = msg_send![decoration.ring_view, setHidden: YES];
    let _: () = msg_send![decoration.view, setHidden: YES];
    let _: () = msg_send![decoration.panel, setIgnoresMouseEvents: YES];
    struct ProbeOwner(id);
    impl Drop for ProbeOwner {
        fn drop(&mut self) {
            unsafe {
                let _: () = msg_send![self.0, orderOut: nil];
                let _: () = msg_send![self.0, release];
            }
        }
    }
    let anchor = ProbeOwner(make_panel(true));
    let anchor_view: id = msg_send![anchor.0, contentView];
    let _: () = msg_send![anchor_view, setWantsLayer: YES];
    let _: () = msg_send![anchor.0, setFrame: ns_rect_from_ax_frame(base) display: NO];
    let _: () = msg_send![anchor.0, orderFront: nil];
    let _: () = msg_send![decoration.ring, orderFront: nil];
    let _: () = msg_send![decoration.panel, orderFront: nil];
    let app: id = msg_send![class!(NSApplication), sharedApplication];
    let _: () = msg_send![app, updateWindows];
    let _: () = msg_send![class!(CATransaction), flush];
    // Allow AppKit's initial ordering/backing transaction to reach the server
    // before testing independent moves of these newly created surfaces.
    let run_loop: id = msg_send![class!(NSRunLoop), currentRunLoop];
    let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.1_f64];
    let _: () = msg_send![run_loop, runUntilDate: until];
    let ring: i64 = msg_send![decoration.ring, windowNumber];
    let title: i64 = msg_send![decoration.panel, windowNumber];
    let ring = crate::companion_motion::Surface {
        id: ring as u32,
        dx: -2.0,
        dy: -24.0,
    };
    let title = crate::companion_motion::Surface {
        id: title as u32,
        dx: 0.0,
        dy: -22.0,
    };
    let anchor_id: i64 = msg_send![anchor.0, windowNumber];
    let last = crate::companion_motion::smoke_pair(base, anchor_id as u32, ring, title)?;
    // Repaint a stale cached origin after direct movement. Production focus /
    // title updates must keep the registration and actual server position.
    crate::companion_motion::register(anchor_id as u32, last, ring, Some(title), true);
    decoration.motion_owner = Some(anchor_id as u32);
    let mut repaint_spec = DecorationSpec {
        owner: spec.owner.clone(),
        tabs: spec.tabs.clone(),
        floating: true,
        focused: false,
    };
    for phase in 0..8 {
        repaint_spec.focused = phase % 2 == 0;
        repaint_spec.tabs[0].title = format!("hidden repaint {phase}");
        decoration.update(&repaint_spec, bounds, 2.0, anchor_id as u32, true);
        let actual = crate::companion_motion::rendered_frame(anchor_id as u32)
            .ok_or("cached repaint dropped motion registration")?;
        if frame_needs_update(actual, last) {
            return Err("cached repaint rewound the tracked origin".into());
        }
    }
    let _: () = msg_send![class!(CATransaction), flush];
    let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.02_f64];
    let _: () = msg_send![run_loop, runUntilDate: until];
    crate::companion_motion::smoke_position(last, ring, title)?;
    decoration.suspend_motion();
    // Returning to the original cached frame must still move the actual server
    // windows back. This catches stale AppKit origins after direct translation.
    decoration.pending_server_frame.set(Some(last));
    decoration.update(&spec, bounds, 2.0, 0, false);
    let _: () = msg_send![app, updateWindows];
    let _: () = msg_send![class!(CATransaction), flush];
    let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.02_f64];
    let _: () = msg_send![run_loop, runUntilDate: until];
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    while crate::companion_motion::smoke_position(base, ring, title).is_err() {
        if std::time::Instant::now() >= deadline {
            return Err("AppKit handoff did not settle within 250 ms".into());
        }
        let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.005_f64];
        let _: () = msg_send![run_loop, runUntilDate: until];
    }
    // Empty clear panels have no visible pixels. Place them inside the display
    // solely to use CoreGraphics' documented front-to-back ordering query.
    // The offscreen list includes windows but does not promise their order.
    let ordering_base = Frame {
        x: screens[0].frame.x + 10.0,
        y: screens[0].frame.y + 50.0,
        width: 30.0,
        height: 30.0,
    };
    let probes = [
        ProbeOwner(make_window(true, true)),
        ProbeOwner(make_panel(true)),
        ProbeOwner(make_panel(true)),
        ProbeOwner(make_window(true, true)),
        ProbeOwner(make_panel(true)),
        ProbeOwner(make_panel(true)),
    ];
    for (index, probe) in probes.iter().enumerate() {
        let level = match index {
            0 => 0_i64,
            3 => 101,
            4 => NS_I3_STATUS_WINDOW_LEVEL,
            5 => NS_I3_TAB_WINDOW_LEVEL,
            _ => NS_DECORATION_WINDOW_LEVEL,
        };
        let _: () = msg_send![probe.0, setLevel: level];
        let view: id = msg_send![probe.0, contentView];
        let _: () = msg_send![view, setWantsLayer: YES];
        let _: () = msg_send![probe.0, setFrame: ns_rect_from_ax_frame(ordering_base) display: NO];
        let _: () = msg_send![probe.0, orderFront: nil];
    }
    let _: () = msg_send![app, updateWindows];
    let _: () = msg_send![class!(CATransaction), flush];
    let until: id = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.1_f64];
    let _: () = msg_send![run_loop, runUntilDate: until];
    let owner_id: i64 = msg_send![probes[0].0, windowNumber];
    let surface = |panel: id| {
        let number: i64 = msg_send![panel, windowNumber];
        crate::companion_motion::Surface {
            id: number as u32,
            dx: 0.0,
            dy: 0.0,
        }
    };
    crate::companion_motion::smoke_independent_tracking(
        ordering_base,
        owner_id as u32,
        surface(probes[1].0),
        surface(probes[2].0),
        surface(probes[3].0).id,
        surface(probes[4].0).id,
        surface(probes[5].0).id,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn drag_gesture(resize: bool) -> Arc<DragGesture> {
        Arc::new(DragGesture {
            // An AX proxy for this test process is sufficient for lifetime
            // checks. No window, query, geometry write or input is involved.
            element: unsafe { AXUIElementCreateApplication(std::process::id() as i32) } as usize,
            window_id: None,
            origin: Frame {
                x: -500.0,
                y: 200.0,
                width: 600.0,
                height: 400.0,
            },
            anchor: (-200.0, 180.0),
            resize,
            cancelled: AtomicBool::new(false),
        })
    }
    #[test]
    fn gesture_targets_use_current_pointer_without_integrating_old_samples() {
        let gesture = drag_gesture(false);
        let far = gesture.target((900.0, -20.0));
        assert_eq!((far.x, far.y), (600.0, 0.0));
        let reverse = gesture.target((-250.0, 185.0));
        assert_eq!((reverse.x, reverse.y), (-550.0, 205.0));
        let resize = drag_gesture(true).target((-900.0, -900.0));
        assert_eq!(
            (resize.x, resize.y, resize.width, resize.height),
            (-500.0, 200.0, 220.0, 140.0)
        );
    }
    #[test]
    fn cancellation_invalidates_a_dequeued_gesture_and_its_final_release_write() {
        let gesture = drag_gesture(false);
        let request = unsafe { gesture.request((10.0, 20.0), false) };
        let mut pending = PendingMove {
            last_gesture: Some(Arc::downgrade(&gesture)),
            ..Default::default()
        };
        // The writer already owns the request; neither the live gesture nor
        // a queued request remains. Cancellation must still reach that writer.
        pending.cancel_gestures();
        assert!(
            request
                .gesture
                .as_ref()
                .unwrap()
                .cancelled
                .load(Ordering::Acquire)
        );
        assert!(pending.last_gesture.is_none());
        assert!(!drag_gesture(false).cancelled.load(Ordering::Acquire));
    }
    #[test]
    fn live_tracking_preserves_caption_offset_while_owner_moves_and_resizes() {
        let old = Frame {
            x: -500.0,
            y: 200.0,
            width: 600.0,
            height: 400.0,
        };
        let new = Frame {
            x: -499.5,
            y: 210.0,
            width: 700.0,
            height: 450.0,
        };
        let initial = geometry(old, Some(22.0), 2.0, 0.5, true);
        let followed = follow_geometry(initial, old, new);
        assert_eq!(followed.title.unwrap().y, new.y - 22.0);
        assert_eq!(followed.title.unwrap().width, 700.0);
        assert_eq!(followed.title.unwrap().height, 22.0);
        assert_eq!(followed.outer.x, new.x - 1.5);
        assert_eq!(followed.outer.height, 475.0);
        assert!(decoration_frame_changed(
            old,
            Frame {
                x: old.x + 0.5,
                ..old
            }
        ));
        assert!(!decoration_frame_changed(old, old));
    }

    #[test]
    fn border_overlap_covers_the_antialiased_seam_without_extra_screen_gap() {
        let owner = Frame {
            x: 100.0,
            y: 200.0,
            width: 600.0,
            height: 400.0,
        };
        let bounds = geometry(owner, None, 2.0, 0.5, true);
        assert_eq!(bounds.outer.x + 2.0, owner.x + 0.5);
        assert_eq!(bounds.outer.width, 603.0);
    }

    #[test]
    fn default_border_stays_outside_client_through_move_and_resize() {
        let config = crate::config::DecorationConfig::default();
        let old = Frame {
            x: 100.0,
            y: 200.0,
            width: 600.0,
            height: 400.0,
        };
        let new = Frame {
            x: -99.5,
            y: 150.0,
            width: 700.0,
            height: 450.0,
        };
        let initial = geometry(
            old,
            Some(22.0),
            config.border_width(),
            config.border_overlap(),
            true,
        );
        let bounds = follow_geometry(initial, old, new);
        let border = config.border_width();
        assert_eq!(bounds.outer.x + border, new.x);
        assert_eq!(
            bounds.outer.x + bounds.outer.width - border,
            new.x + new.width
        );
        assert_eq!(bounds.outer.y + border, new.y - 22.0);
        assert_eq!(
            bounds.outer.y + bounds.outer.height - border,
            new.y + new.height
        );
    }
    #[test]
    fn external_heading_stays_outside_native_chrome_and_border_only_has_no_heading() {
        let owner = Frame {
            x: 100.0,
            y: 200.0,
            width: 600.0,
            height: 400.0,
        };
        let external = geometry(owner, Some(22.0), 2.0, 0.0, true);
        let dialog = geometry(owner, None, 2.0, 0.0, true);
        assert_eq!(external.title.unwrap().y + 22.0, owner.y);
        assert_eq!(external.outer.y, 176.0);
        assert_eq!(external.outer.height, 426.0);
        assert!(dialog.title.is_none());
        assert_eq!(dialog.outer.y, 198.0);
        assert_eq!(dialog.outer.height, 404.0);
    }
    #[test]
    fn clamp_reserves_caption_and_border_on_negative_origin_display() {
        let usable = Frame {
            x: -1200.0,
            y: -800.0,
            width: 1200.0,
            height: 750.0,
        };
        let frame = clamp_floating_frame(
            Frame {
                x: -1300.0,
                y: -900.0,
                width: 800.0,
                height: 600.0,
            },
            usable,
            22.0,
            2.0,
        );
        assert_eq!(frame.x, -1198.0);
        assert_eq!(frame.y, -776.0);
        assert!(frame.y + frame.height + 2.0 <= usable.y + usable.height);
    }
    #[test]
    fn decoration_rules_override_in_order_without_changing_layout_membership() {
        let config: AppConfig = toml::from_str(
            r#"
            [[decoration_rules]]
            bundle_id = "app.test"
            enabled = false
            [[decoration_rules]]
            bundle_id = "app.test"
            title_contains = "document"
            enabled = true
            titlebar_mode = "replace"
            native_titlebar_height = 28
        "#,
        )
        .unwrap();
        assert!(!policy_for_identity(&config, Some("app.test"), "preferences").enabled);
        let document = policy_for_identity(&config, Some("app.test"), "document");
        assert!(document.enabled);
        // Retired Design C rule keys deserialize but cannot cover native chrome.
    }
    #[test]
    fn tab_hit_testing_clamps_edges_to_stable_member_indices() {
        assert_eq!(tab_at(-1.0, 300.0, 3), 0);
        assert_eq!(tab_at(101.0, 300.0, 3), 1);
        assert_eq!(tab_at(300.0, 300.0, 3), 2);
    }
}
