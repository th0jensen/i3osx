use crate::config::*;
use crate::corners::CornerPreference;
use crate::decoration::{self, DecorationPolicy, DecorationSpec, Decorations, GeometryWorker};
use crate::events::ax_observer_callback;
use crate::layout::*;
use crate::model::*;
use crate::native::*;
use crate::overlay::TabOverlay;
use core_foundation::base::{CFRelease, CFRetain, CFTypeRef};
use libc::pid_t;
use objc::{sel, sel_impl};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::ptr;

#[derive(Clone)]
pub(crate) struct SpaceSplitState {
    signature: Vec<WindowKey>,
    roots: Vec<Vec<SplitNode>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OverlayRefreshAction {
    Hide,
    PreserveDisabled,
    Update,
}

#[derive(Clone, Copy, Debug)]
struct SplitResizeLimit {
    vertical: bool,
    coordinate: f64,
    blocked_direction: f64,
}

impl SplitResizeLimit {
    fn between(requested: (f64, f64), capped: (f64, f64)) -> Option<Self> {
        let x_delta = requested.0 - capped.0;
        let y_delta = requested.1 - capped.1;
        let (vertical, coordinate, blocked_direction) = if x_delta.abs() >= y_delta.abs() {
            (true, capped.0, x_delta.signum())
        } else {
            (false, capped.1, y_delta.signum())
        };
        (blocked_direction != 0.0).then_some(Self {
            vertical,
            coordinate,
            blocked_direction,
        })
    }

    fn clamp(self, cursor: (f64, f64)) -> Option<(f64, f64)> {
        let coordinate = if self.vertical { cursor.0 } else { cursor.1 };
        if coordinate * self.blocked_direction < self.coordinate * self.blocked_direction {
            return None;
        }
        Some(if self.vertical {
            (self.coordinate, cursor.1)
        } else {
            (cursor.0, self.coordinate)
        })
    }
}

#[derive(Clone, Debug)]
struct SplitResizeSession {
    screen_index: usize,
    root_index: usize,
    divider: SplitDivider,
    split_frame: Frame,
    preview_root: SplitNode,
    dragged_key: Option<WindowKey>,
    peer_keys: HashSet<WindowKey>,
    peer_frames: HashMap<WindowKey, Frame>,
    shrink_stall_samples: u8,
    resize_limit: Option<SplitResizeLimit>,
}

#[derive(Clone, Copy, Debug)]
struct FrameTransition {
    target: Frame,
    attempts: u8,
}

#[derive(Default)]
struct ExternalWindowDrag {
    active: bool,
    geometry_observed: bool,
    settlement_pending: bool,
}

impl ExternalWindowDrag {
    fn begin(&mut self) -> bool {
        if self.active {
            return false;
        }
        self.active = true;
        self.geometry_observed = false;
        self.settlement_pending = false;
        true
    }

    fn observe_geometry(&mut self) {
        if self.active {
            self.geometry_observed = true;
        }
    }

    fn end(&mut self) -> Option<bool> {
        if !self.active {
            return None;
        }
        self.active = false;
        let geometry_observed = std::mem::take(&mut self.geometry_observed);
        self.settlement_pending = !geometry_observed;
        Some(geometry_observed)
    }

    fn enforcement_suspended(&self) -> bool {
        self.active || self.settlement_pending
    }

    fn finish_settlement(&mut self) -> bool {
        std::mem::take(&mut self.settlement_pending)
    }
}

struct ObservedWindowIdentity {
    element: AXUIElementRef,
    key: WindowKey,
}

struct FloatingGroup {
    members: Vec<PersistentWindowKey>,
    active: Option<WindowKey>,
}

impl ObservedWindowIdentity {
    unsafe fn new(element: AXUIElementRef, key: WindowKey) -> Self {
        CFRetain(element as CFTypeRef);
        Self { element, key }
    }
}

impl Drop for ObservedWindowIdentity {
    fn drop(&mut self) {
        unsafe {
            CFRelease(self.element as CFTypeRef);
        }
    }
}

pub(crate) struct WindowManager {
    pub(crate) overlays: Vec<TabOverlay>,
    pub(crate) windows: Vec<ManagedWindow>,
    pub(crate) floating_inventory: Vec<ManagedWindow>,
    decorations: RefCell<Decorations>,
    decoration_policies: HashMap<WindowKey, DecorationPolicy>,
    native_focused: Option<WindowKey>,
    previous_floating_focus: Option<WindowKey>,
    last_floating_focus: Option<WindowKey>,
    floating_groups: Vec<FloatingGroup>,
    decoration_drag: Option<()>,
    geometry_worker: GeometryWorker,
    corners: CornerPreference,
    pub(crate) focused: Option<ManagedWindow>,
    focused_is_authoritative: bool,
    pub(crate) config: AppConfig,
    pub(crate) bottom_padding: f64,
    pub(crate) floating_windows: HashSet<PersistentWindowKey>,
    pub(crate) tab_order: Vec<WindowKey>,
    pub(crate) persisted_tab_order: Vec<PersistentWindowKey>,
    pub(crate) split_roots: Vec<Vec<SplitNode>>,
    pub(crate) persisted_split_forests: Vec<Vec<PersistentSplitNode>>,
    pub(crate) chrome_identities: Vec<ChromeIdentity>,
    pub(crate) pending_split: Option<PendingSplit>,
    pub(crate) last_split_orientation: SplitOrientation,
    pub(crate) observed_pids: HashSet<pid_t>,
    observed_windows: Vec<ObservedWindowIdentity>,
    pub(crate) ax_observers: Vec<(pid_t, AXObserverRef)>,
    pub(crate) known_screens: Vec<ScreenInfo>,
    pub(crate) menu_bar_frames: Vec<Option<Frame>>,
    pub(crate) space_focus_history: Vec<(Vec<WindowKey>, WindowKey)>,
    pub(crate) space_split_history: Vec<SpaceSplitState>,
    pub(crate) space_change_pending: bool,
    pub(crate) space_overlay_suppressed: bool,
    pub(crate) fullscreen_overlay_suppressed: bool,
    pub(crate) fullscreen_overlay_origin: Option<WindowKey>,
    pub(crate) space_change_generation: u64,
    pub(crate) paused: bool,
    split_resize_session: Option<SplitResizeSession>,
    external_window_drag: ExternalWindowDrag,
    frame_transitions: HashMap<WindowKey, FrameTransition>,
}

impl WindowManager {
    unsafe fn prepare_decorations(&mut self) {
        let mut policies = HashMap::new();
        for window in &self.floating_inventory {
            let policy = decoration::policy_for(&self.config, window);
            policies.insert(window.key(), policy);
        }
        self.decoration_policies = policies;
        // Reserve room only when a floater is first decorated or ends a drag. Never
        // fight a native drag, resize, or fullscreen transition with corrective writes.
        let screens = screen_infos();
        let mouse_down: u64 = objc::msg_send![objc::class!(NSEvent), pressedMouseButtons];
        if mouse_down == 0 && self.decoration_drag.is_none() {
            for window in &mut self.floating_inventory {
                if window.decoration_only || self.native_focused.as_ref() != Some(&window.key()) {
                    continue;
                }
                let Some(policy) = self.decoration_policies.get(&window.key()) else {
                    continue;
                };
                if !policy.enabled {
                    continue;
                }
                let Some(index) = screen_index_for_frame(&screens, window.frame) else {
                    continue;
                };
                let above = if self.config.decorations.floating_titlebar {
                    self.config.decorations.title_height()
                } else {
                    0.0
                };
                let usable = frame_with_bottom_padding(screens[index].frame, self.bottom_padding);
                let target = decoration::clamp_floating_frame(
                    window.frame,
                    usable,
                    above,
                    self.config.decorations.border_width()
                        - self.config.decorations.border_overlap(),
                );
                if frame_needs_update(window.frame, target) {
                    self.geometry_worker
                        .submit(window.element, window.window_id, target);
                }
            }
        }
    }

    pub(crate) unsafe fn refresh_decorations(&self) {
        self.paint_decorations(true);
    }

    pub(crate) unsafe fn mission_control_changed(&mut self) {
        crate::companion_motion::release_interaction();
        self.cancel_split_resize();
        self.decoration_drag = None;
        self.geometry_worker.cancel_pending();
        self.hide_overlays();
        if !crate::mission_control::active() {
            crate::events::schedule_refresh_next_run_loop();
        }
    }

    pub(crate) unsafe fn begin_decoration_interaction(
        &self,
        cursor: (f64, f64),
        target: MouseEventTarget,
    ) -> Option<u32> {
        if crate::mission_control::active() {
            return None;
        }
        let snapshots = cg_window_snapshots();
        let tracked = |s: &CGWindowSnapshot| {
            self.floating_inventory
                .iter()
                .chain(self.windows.iter())
                .any(|w| w.window_id == Some(s.window_id) && w.pid == s.owner_pid)
        };
        let owner = pointer_window(
            &snapshots,
            cursor,
            target,
            std::process::id() as i32,
            tracked,
        )
        .filter(|s| tracked(s))
        .map(|s| s.window_id);
        crate::companion_motion::interact(owner);
        self.decorations.borrow_mut().sync_focus();
        self.redraw_tab_focus_from_cache();
        owner
    }

    pub(crate) unsafe fn refresh_decorations_passive(&self) {
        self.paint_decorations(false);
    }

    pub(crate) unsafe fn poll_decorations(&mut self) {
        if crate::mission_control::active() {
            return;
        }
        let buttons: u64 = objc::msg_send![objc::class!(NSEvent), pressedMouseButtons];
        if buttons == 0 && self.decoration_drag.take().is_some() {
            self.geometry_worker.end_drag();
            crate::companion_motion::release_interaction();
            crate::events::schedule_refresh_next_run_loop();
        }
        if buttons != 0 {
            self.track_decoration_frames();
        } else {
            self.refresh_decorations_passive();
        }
    }

    pub(crate) unsafe fn track_decoration_frames(&self) {
        if crate::mission_control::active()
            || self.paused
            || self.space_overlay_suppressed
            || self.fullscreen_overlay_suppressed
        {
            return;
        }
        self.decorations.borrow_mut().track_live();
    }

    pub(crate) unsafe fn track_decoration_owner(&self, owner: u32) {
        if !crate::companion_motion::is_active(owner)
            || crate::mission_control::active()
            || self.paused
            || self.space_overlay_suppressed
            || self.fullscreen_overlay_suppressed
        {
            return;
        }
        if let Some(frame) = crate::window_events::live_bounds(owner) {
            self.decorations.borrow_mut().track_frame(owner, frame);
        }
    }

    pub(crate) unsafe fn window_server_decorations_changed(
        &self,
        leaving: &[u32],
        reordered: &[u32],
        moved: &[u32],
    ) {
        for &id in leaving {
            self.decorations.borrow_mut().window_leaving(id);
        }
        let buttons: u64 = objc::msg_send![objc::class!(NSEvent), pressedMouseButtons];
        if buttons & 3 != 0 {
            // Raising a dragged owner can emit repeated reorder notifications.
            // Keep its existing companions above it without scanning every CG
            // window, rebuilding specs or reordering unrelated floaters.
            if !self.paused && !self.space_overlay_suppressed && !self.fullscreen_overlay_suppressed
            {
                self.decorations.borrow_mut().reorder_owners(reordered);
            }
            for &owner in moved {
                self.track_decoration_owner(owner);
            }
        } else if !reordered.is_empty() || !leaving.is_empty() {
            self.paint_decorations(!reordered.is_empty());
        } else {
            for &owner in moved {
                self.track_decoration_owner(owner);
            }
        }
    }

    unsafe fn paint_decorations(&self, reorder: bool) {
        if self.paused
            || crate::mission_control::active()
            || self.space_overlay_suppressed
            || self.fullscreen_overlay_suppressed
            || !self.config.decorations.enabled
        {
            self.decorations.borrow().hide();
            return;
        }
        let snapshots = cg_window_snapshots();
        let mut specs = Vec::new();
        for (floating, windows) in [(true, &self.floating_inventory)] {
            for window in windows {
                let key = window.key();
                let Some(policy) = self.decoration_policies.get(&key) else {
                    continue;
                };
                if !policy.enabled {
                    continue;
                }
                let Some(snapshot) = snapshots
                    .iter()
                    .find(|s| Some(s.window_id) == window.window_id && s.owner_pid == window.pid)
                else {
                    continue;
                };
                let mut tabs = vec![key.clone()];
                if floating
                    && let Some(group) = self
                        .floating_groups
                        .iter()
                        .find(|g| g.members.iter().any(|p| p.matches_runtime(&key)))
                {
                    let available: Vec<_> = group
                        .members
                        .iter()
                        .filter_map(|p| {
                            self.floating_inventory
                                .iter()
                                .find(|w| !w.decoration_only && p.matches_runtime(&w.key()))
                        })
                        .collect();
                    let active = group
                        .active
                        .as_ref()
                        .and_then(|active| available.iter().find(|w| w.key() == *active))
                        .or_else(|| available.first());
                    if active.is_some_and(|active| active.key() != key) {
                        continue;
                    }
                    tabs = available.iter().map(|w| w.key()).collect();
                }
                let mut owner = window.clone();
                let focused = self.native_focused.as_ref() == Some(&key);
                if window
                    .window_id
                    .is_some_and(crate::companion_motion::is_active)
                {
                    owner.frame = owner
                        .window_id
                        .and_then(|id| crate::window_events::live_bounds(id))
                        .unwrap_or(snapshot.frame);
                }
                specs.push(DecorationSpec {
                    owner,
                    floating,
                    tabs,
                    focused,
                });
            }
        }
        crate::window_events::watch(specs.iter().filter_map(|s| s.owner.window_id).collect());
        self.decorations
            .borrow_mut()
            .sync(specs, &self.config, reorder);
    }

    unsafe fn reconcile_floating_groups(&mut self) {
        if let Some(focused) = &self.native_focused
            && self.floating_inventory.iter().any(|w| w.key() == *focused)
        {
            if self.last_floating_focus.as_ref() != Some(focused) {
                self.previous_floating_focus = self.last_floating_focus.replace(focused.clone());
            }
        }
        for group in &mut self.floating_groups {
            let available: Vec<_> = group
                .members
                .iter()
                .filter_map(|p| {
                    self.floating_inventory
                        .iter()
                        .find(|w| !w.decoration_only && p.matches_runtime(&w.key()))
                })
                .collect();
            if available.is_empty() {
                continue;
            }
            let native_active = self
                .native_focused
                .as_ref()
                .and_then(|key| available.iter().find(|w| w.key() == *key));
            let active = native_active
                .or_else(|| {
                    group
                        .active
                        .as_ref()
                        .and_then(|key| available.iter().find(|w| w.key() == *key))
                })
                .unwrap_or(&available[0]);
            group.active = Some(active.key());
            if native_active.is_none() {
                continue;
            }
            let active_frame = ax_frame(active.element).unwrap_or(active.frame);
            for member in &available {
                if member.key() != active.key() && frame_needs_update(member.frame, active_frame) {
                    // Group membership deliberately shares a frame; independent floaters
                    // never enter this path. The active app's accepted size wins.
                    let _ = set_ax_frame(member.element, active_frame);
                }
            }
        }
    }

    pub(crate) unsafe fn join_floating_group(&mut self) {
        let Some(focused) = discover_frontmost_focus().and_then(|focused| {
            self.floating_inventory
                .iter()
                .find(|w| !w.decoration_only && w.same_window(&focused))
                .cloned()
        }) else {
            eprintln!("i3osx: float a window before joining a floating tab group");
            return;
        };
        let screens = screen_infos();
        let focused_screen = screen_index_for_frame(&screens, focused.frame);
        let peer = self
            .previous_floating_focus
            .as_ref()
            .and_then(|key| {
                self.floating_inventory
                    .iter()
                    .find(|w| !w.decoration_only && w.key() == *key && w.key() != focused.key())
            })
            .filter(|w| screen_index_for_frame(&screens, w.frame) == focused_screen)
            .or_else(|| {
                self.floating_inventory.iter().find(|w| {
                    !w.decoration_only
                        && w.key() != focused.key()
                        && screen_index_for_frame(&screens, w.frame) == focused_screen
                })
            })
            .cloned();
        let Some(peer) = peer else {
            eprintln!("i3osx: no other floating window on this display to join");
            return;
        };
        let key = focused.key();
        let peer_key = peer.key();
        self.detach_floating_key(&key);
        if let Some(group) = self
            .floating_groups
            .iter_mut()
            .find(|g| g.members.iter().any(|p| p.matches_runtime(&peer_key)))
        {
            group.members.push(key.persistent());
            group.active = Some(key.clone());
        } else {
            self.floating_groups.push(FloatingGroup {
                members: vec![peer_key.persistent(), key.persistent()],
                active: Some(key.clone()),
            });
        }
        let _ = set_ax_frame(focused.element, peer.frame);
        self.native_focused = Some(key);
        self.claim_native_focus(&focused);
        self.persist_state();
        self.refresh();
    }

    fn detach_floating_key(&mut self, key: &WindowKey) {
        for group in &mut self.floating_groups {
            group.members.retain(|p| !p.matches_runtime(key));
            if group.active.as_ref() == Some(key) {
                group.active = None;
            }
        }
        self.floating_groups.retain(|g| g.members.len() > 1);
    }

    pub(crate) unsafe fn leave_floating_group(&mut self) {
        if let Some(focused) = discover_frontmost_focus() {
            self.detach_floating_key(&focused.key());
            self.persist_state();
            self.refresh();
        }
    }

    pub(crate) unsafe fn begin_decoration_drag(
        &mut self,
        token: u64,
        tab: usize,
        cursor: (f64, f64),
        resize: bool,
    ) {
        if crate::mission_control::active()
            || self.paused
            || self.space_overlay_suppressed
            || self.fullscreen_overlay_suppressed
        {
            return;
        }
        let target = self.decorations.borrow().target(token, tab);
        let Some((key, floating, selected_active)) = target else {
            return;
        };
        let window = self
            .floating_inventory
            .iter()
            .chain(&self.windows)
            .find(|w| w.key() == key)
            .cloned();
        let Some(window) = window else {
            return;
        };
        self.native_focused = Some(key.clone());
        crate::companion_motion::interact(window.window_id);
        self.claim_native_focus(&window);
        for group in &mut self.floating_groups {
            if group.members.iter().any(|p| p.matches_runtime(&key)) {
                group.active = Some(key.clone());
            }
        }
        // Switching a tab changes the companion's owner. Do not leave a drag
        // captured by the old panel while that panel is being replaced.
        if floating && selected_active {
            let origin = window
                .window_id
                .and_then(|id| crate::window_events::live_bounds(id))
                .or_else(|| ax_frame(window.element))
                .unwrap_or(window.frame);
            self.geometry_worker.begin_drag(
                window.element,
                window.window_id,
                origin,
                cursor,
                resize,
            );
            self.decoration_drag = Some(());
            crate::events::start_decoration_tracking();
        }
        self.refresh_decorations();
        self.redraw_tab_focus_from_cache();
    }

    pub(crate) fn end_decoration_drag(&mut self) {
        self.decoration_drag = None;
        self.geometry_worker.end_drag();
        crate::companion_motion::release_interaction();
    }

    pub(crate) unsafe fn decoration_geometry_changed(&mut self, element: AXUIElementRef) -> bool {
        if let Some(window) = self
            .floating_inventory
            .iter_mut()
            .find(|w| ax_elements_equal(w.element, element))
        {
            if crate::mission_control::active()
                || !window
                    .window_id
                    .is_some_and(crate::companion_motion::is_active)
            {
                return true;
            }
            if let Some(frame) = window
                .window_id
                .and_then(|id| crate::window_events::live_bounds(id))
                .or_else(|| ax_frame(element))
            {
                window.frame = frame;
                if let Some(id) = window.window_id {
                    self.decorations.borrow_mut().track_frame(id, frame);
                }
            }
            return true;
        }
        false
    }

    pub(crate) unsafe fn new(bottom_padding: f64) -> Self {
        let config = load_config();
        let state = load_state();
        let mut corners = CornerPreference::new();
        corners.reconcile(config.decorations.square_client_corners);
        let floating_groups = state
            .floating_groups
            .iter()
            .filter(|g| g.len() > 1)
            .map(|members| FloatingGroup {
                members: members.clone(),
                active: None,
            })
            .collect();
        let persisted_split_forests = if state.split_forests.is_empty() {
            state
                .split_roots
                .iter()
                .map(|root| root.iter().cloned().collect())
                .collect()
        } else {
            state.split_forests.clone()
        };
        Self {
            overlays: Vec::new(),
            windows: Vec::new(),
            floating_inventory: Vec::new(),
            decorations: RefCell::new(Decorations::default()),
            decoration_policies: HashMap::new(),
            native_focused: None,
            previous_floating_focus: None,
            last_floating_focus: None,
            floating_groups,
            decoration_drag: None,
            geometry_worker: GeometryWorker::new(),
            corners,
            focused: None,
            focused_is_authoritative: false,
            config,
            bottom_padding,
            floating_windows: state.floating.into_iter().collect(),
            tab_order: Vec::new(),
            persisted_tab_order: state.tab_order,
            split_roots: Vec::new(),
            persisted_split_forests,
            chrome_identities: Vec::new(),
            pending_split: None,
            last_split_orientation: SplitOrientation::Vertical,
            observed_pids: HashSet::new(),
            observed_windows: Vec::new(),
            ax_observers: Vec::new(),
            known_screens: Vec::new(),
            menu_bar_frames: Vec::new(),
            space_focus_history: Vec::new(),
            space_split_history: Vec::new(),
            space_change_pending: false,
            space_overlay_suppressed: false,
            fullscreen_overlay_suppressed: false,
            fullscreen_overlay_origin: None,
            space_change_generation: 0,
            paused: false,
            split_resize_session: None,
            external_window_drag: ExternalWindowDrag::default(),
            frame_transitions: HashMap::new(),
        }
    }

    pub(crate) unsafe fn refresh(&mut self) {
        if crate::mission_control::active() {
            self.hide_overlays();
            return;
        }
        let _pool = AutoreleasePoolGuard::new();
        if crate::events::take_screen_parameters_change_pending() {
            self.begin_screen_parameters_change();
            return;
        }
        if self.split_resize_session.is_some()
            || self.external_window_drag.enforcement_suspended()
            || self.decoration_drag.is_some()
        {
            return;
        }
        let buttons: u64 = objc::msg_send![objc::class!(NSEvent), pressedMouseButtons];
        if buttons & 3 != 0 {
            // Focus/title events can queue discovery between mouse-down and the
            // first drag event. Cross-process AX discovery here can stall the
            // very first motion even though subsequent frames use the fast path.
            self.track_decoration_frames();
            crate::events::start_decoration_tracking();
            return;
        }
        if self.paused {
            crate::spacebar::hide_panels();
            self.hide_overlays();
            return;
        }

        let previous_focus = self.focused.clone();
        let had_previous_focus = previous_focus.is_some();
        let previous_signature = window_set_signature(&self.windows);
        if self.focused_is_authoritative {
            self.remember_space_focus(&previous_signature, previous_focus.as_ref());
        }
        self.remember_space_splits(&previous_signature);
        let ax_focus = discover_frontmost_focus();
        self.native_focused = ax_focus.as_ref().map(ManagedWindow::key);
        let focused_fullscreen = ax_focus
            .as_ref()
            .is_some_and(|window| ax_bool(window.element, "AXFullScreen").unwrap_or(false));
        if focused_fullscreen {
            self.fullscreen_overlay_suppressed = true;
            self.fullscreen_overlay_origin = ax_focus.as_ref().map(ManagedWindow::key);
        }
        if overlay_refresh_action(
            self.paused,
            self.space_overlay_suppressed,
            self.fullscreen_overlay_suppressed,
            focused_fullscreen,
        ) == OverlayRefreshAction::PreserveDisabled
        {
            self.suspend_overlay_input();
            let screens = screen_infos();
            self.known_screens = screens.clone();
            self.prune_disconnected_overlays(&screens);
            crate::spacebar::show_panels();
            return;
        }
        let (discovered_windows, floating_inventory) =
            discover_window_inventory(&self.config, &self.floating_windows);
        self.floating_inventory = floating_inventory;
        // Match the focused AX window back to the discovered native identity;
        // auxiliary wrappers may expose a different AX object or parent CG ID.
        if let Some(focused) = &ax_focus {
            self.native_focused = discovered_windows
                .iter()
                .chain(&self.floating_inventory)
                .find(|window| window.same_ax_window(focused))
                .or_else(|| {
                    discovered_windows
                        .iter()
                        .chain(&self.floating_inventory)
                        .find(|window| window.same_window(focused))
                })
                .map(ManagedWindow::key)
                .or_else(|| Some(focused.key()));
        }
        // App switches can happen while cross-process discovery is blocked.
        // A completed read from the previous application must not revive it.
        if self
            .native_focused
            .as_ref()
            .is_some_and(|key| Some(key.pid) != frontmost_application_pid())
        {
            self.application_focus_changed();
            crate::events::schedule_refresh_next_run_loop();
            return;
        }
        crate::companion_motion::confirm_native_focus(
            self.native_focused.as_ref().and_then(|key| key.window_id),
        );
        self.reconcile_floating_groups();
        if discovered_windows.len() != self.windows.len() {
            eprintln!(
                "i3osx: managed window count changed {} -> {}",
                self.windows.len(),
                discovered_windows.len()
            );
        }
        let previous_windows = std::mem::replace(&mut self.windows, discovered_windows);
        self.stabilize_runtime_identities(&previous_windows);
        self.prepare_decorations();
        self.stabilize_chrome_identities();
        let tabbed_window_handoff =
            self.stabilize_tabbed_window_focus(&previous_windows, ax_focus.as_ref());
        let current_keys: HashSet<WindowKey> =
            self.windows.iter().map(ManagedWindow::key).collect();
        self.frame_transitions
            .retain(|key, _| current_keys.contains(key));
        self.ensure_ax_observers();
        self.reconcile_tab_order();
        for (index, window) in self.windows.iter_mut().enumerate() {
            window.manager_index = index;
        }
        let screens = screen_infos();
        self.known_screens = screens.clone();
        self.update_menu_bar_frames(&screens);
        self.ensure_active_overlays(&screens);
        let current_signature = window_set_signature(&self.windows);
        let signature_changed = current_signature != previous_signature;
        if let Some(roots) = split_roots_for_transition(
            &previous_signature,
            &current_signature,
            &self.split_roots,
            &self.space_split_history,
            self.space_change_pending,
            screens.len(),
        ) {
            if roots.iter().any(|forest| !forest.is_empty()) {
                eprintln!("i3osx: restored cached split forest for current Space");
            }
            self.split_roots = roots;
        }
        self.ensure_split_root_count(screens.len());
        let previous_focus = previous_focus.as_ref().and_then(|focused| {
            self.windows
                .iter()
                .find(|window| window.same_window(focused))
                .cloned()
        });
        let cold_start = ax_focus.is_none() && !had_previous_focus;

        let restore_space_focus =
            should_restore_space_focus(signature_changed, self.space_change_pending);
        self.space_change_pending = false;
        let recalled_focus = restore_space_focus
            .then(|| self.recall_space_focus(&current_signature))
            .flatten();

        let exact_managed_focus = ax_focus.as_ref().and_then(|focused| {
            self.windows
                .iter()
                .find(|window| window.same_ax_window(focused))
                .cloned()
        });
        let inferred_identity_focus = ax_focus.as_ref().and_then(|focused| {
            self.windows
                .iter()
                .find(|window| window.same_window(focused))
                .cloned()
        });
        let retained_authoritative_focus = exact_managed_focus.is_none().then(|| {
            ax_focus.as_ref().and_then(|focused| {
                self.observed_windows
                    .iter()
                    .find(|observed| unsafe {
                        ax_elements_equal(observed.element, focused.element)
                    })
                    .map(|observed| {
                        let mut focused = focused.clone();
                        focused.bundle_id = observed.key.bundle_id.clone();
                        focused.window_id = observed.key.window_id;
                        focused.title = observed.key.title.clone();
                        focused
                    })
            })
        });
        // NSWorkspace identifies the application that the user actually brought forward.
        // Its exact AX focused window is authoritative for passive restacking; waiting for
        // the system-wide AXFocusedWindow only made Cmd-Tab timing-dependent. A retained
        // identity keeps this deterministic through transient discovery omissions.
        let authoritative_focus = exact_managed_focus
            .clone()
            .or_else(|| retained_authoritative_focus.flatten());
        let inferred_focus = authoritative_focus
            .is_none()
            .then(|| {
                exact_managed_focus
                    .clone()
                    .or(inferred_identity_focus.clone())
                    .or_else(|| {
                        ax_focus.as_ref().and_then(|focused| {
                            let mut geometric_candidates =
                                self.windows.iter().filter(|window| window.matches(focused));
                            let geometric_candidate = geometric_candidates.next();
                            geometric_candidate
                                .filter(|_| geometric_candidates.next().is_none())
                                .cloned()
                                .or_else(|| {
                                    let mut pid_candidates = self
                                        .windows
                                        .iter()
                                        .filter(|window| window.pid == focused.pid);
                                    let pid_candidate = pid_candidates.next();
                                    pid_candidate
                                        .filter(|_| pid_candidates.next().is_none())
                                        .cloned()
                                })
                        })
                    })
            })
            .flatten();
        let cold_start_focus = cold_start.then(|| self.windows.first().cloned()).flatten();
        let (focused, authoritative) = resolve_refresh_focus(
            authoritative_focus,
            inferred_focus,
            recalled_focus.clone(),
            previous_focus,
            cold_start_focus,
        );
        self.focused = focused;
        self.focused_is_authoritative = authoritative;

        if self.focused_is_authoritative && (!signature_changed || recalled_focus.is_some()) {
            let current_focus = self.focused.clone();
            self.remember_space_focus(&current_signature, current_focus.as_ref());
        }

        let groups = build_screen_groups(&screens, &self.windows);
        let state_changed = self.reconcile_split_roots(&groups) || tabbed_window_handoff;
        let state_changed = self.consume_pending_split(&screens, &groups) || state_changed;
        self.apply_layout(&screens, &groups);
        self.update_overlays(&screens, &groups);
        self.remember_chrome_identities();
        self.refresh_decorations();
        self.remember_space_splits(&current_signature);
        if state_changed {
            self.persist_state();
        }
    }

    pub(crate) fn stabilize_runtime_identities(&mut self, previous_windows: &[ManagedWindow]) {
        let mut used_previous = HashSet::new();
        let mut replacements = Vec::new();

        for current in &mut self.windows {
            // AX identity is stronger than mutable metadata. Discovery now resolves the
            // native CG window ID directly; an exact AX match migrates split state if that
            // native ID legitimately changes without confusing same-process windows.
            let exact_ax_match = previous_windows
                .iter()
                .enumerate()
                .find(|(index, previous)| {
                    !used_previous.contains(index) && previous.same_ax_window(current)
                });
            let metadata_match = exact_ax_match.or_else(|| {
                previous_windows
                    .iter()
                    .enumerate()
                    .find(|(index, previous)| {
                        !used_previous.contains(index) && previous.same_window(current)
                    })
            });
            let previous_key = if let Some((previous_index, previous)) = metadata_match {
                used_previous.insert(previous_index);
                previous.key()
            } else if let Some(observed) = self
                .observed_windows
                .iter()
                .find(|observed| unsafe { ax_elements_equal(observed.element, current.element) })
            {
                observed.key.clone()
            } else {
                continue;
            };

            let current_key = current.key();
            if window_key_metadata_matches(&previous_key, &current_key) {
                continue;
            }
            replacements.push((previous_key, current_key, current.title.clone()));
        }

        for (previous, current, title) in replacements {
            eprintln!(
                "i3osx: preserved split identity for '{}' across title/window-id change",
                title
            );
            self.replace_window_key_in_state(&previous, &current);
        }
    }

    pub(crate) fn stabilize_tabbed_window_focus(
        &mut self,
        previous_windows: &[ManagedWindow],
        native_focus: Option<&ManagedWindow>,
    ) -> bool {
        if self.space_change_pending {
            return false;
        }
        let Some(focused) = native_focus.and_then(|focused| {
            self.windows
                .iter()
                .find(|window| window.same_ax_window(focused))
                .cloned()
        }) else {
            return false;
        };
        let focused_key = focused.key();
        let split_keys: Vec<WindowKey> = self
            .split_roots
            .iter()
            .flatten()
            .flat_map(split_tree_leaf_keys)
            .collect();
        if split_keys.iter().any(|key| key == &focused_key) {
            return false;
        }

        let matching_sources: Vec<&WindowKey> = split_keys
            .iter()
            .filter(|key| key.pid == focused.pid && key.bundle_id == focused.bundle_id)
            .collect();
        let [source] = matching_sources.as_slice() else {
            return false;
        };
        let source_frame = self
            .windows
            .iter()
            .chain(previous_windows)
            .find(|window| &window.key() == *source)
            .map(|window| window.frame)
            .or_else(|| {
                self.chrome_identities
                    .iter()
                    .find(|identity| &identity.key == *source)
                    .map(|identity| identity.frame)
            });
        let Some(source_frame) = source_frame else {
            return false;
        };
        if !should_handoff_tabbed_split_slot(
            source,
            &focused_key,
            source_frame,
            focused.frame,
            self.space_change_pending,
            matching_sources.len(),
        ) {
            return false;
        }

        let source = (**source).clone();
        self.replace_window_key_in_state(&source, &focused_key);
        eprintln!(
            "i3osx: handed split slot to focused tabbed window pid={} window_id={:?}",
            focused.pid, focused.window_id
        );
        true
    }

    pub(crate) fn stabilize_chrome_identities(&mut self) {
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

    pub(crate) fn replace_window_key_in_state(
        &mut self,
        previous: &WindowKey,
        current: &WindowKey,
    ) {
        for key in &mut self.tab_order {
            if key == previous {
                *key = current.clone();
            }
        }

        for root in self.split_roots.iter_mut().flatten() {
            replace_key_in_split_node(root, previous, current);
        }

        if let Some(transition) = self.frame_transitions.remove(previous) {
            self.frame_transitions.insert(current.clone(), transition);
        }
        for observed in &mut self.observed_windows {
            if observed.key == *previous {
                observed.key = current.clone();
            }
        }
        for identity in &mut self.chrome_identities {
            if identity.key == *previous {
                identity.key = current.clone();
            }
        }
        if self.fullscreen_overlay_origin.as_ref() == Some(previous) {
            self.fullscreen_overlay_origin = Some(current.clone());
        }
        if let Some(session) = &mut self.split_resize_session {
            replace_key_in_split_node(&mut session.preview_root, previous, current);
            if session.dragged_key.as_ref() == Some(previous) {
                session.dragged_key = Some(current.clone());
            }
            if session.peer_keys.remove(previous) {
                session.peer_keys.insert(current.clone());
            }
            if let Some(frame) = session.peer_frames.remove(previous) {
                session.peer_frames.insert(current.clone(), frame);
            }
        }

        if let Some(pending) = &mut self.pending_split
            && pending.anchor == *previous
        {
            pending.anchor = current.clone();
        }

        let previous_persistent = previous.persistent();
        let current_persistent = current.persistent();

        for key in &mut self.persisted_tab_order {
            if *key == previous_persistent {
                *key = current_persistent.clone();
            }
        }

        for root in self.persisted_split_forests.iter_mut().flatten() {
            replace_key_in_persistent_split_node(root, &previous_persistent, &current_persistent);
        }

        for state in &mut self.space_split_history {
            for key in &mut state.signature {
                if key == previous {
                    *key = current.clone();
                }
            }
            for root in state.roots.iter_mut().flatten() {
                replace_key_in_split_node(root, previous, current);
            }
            sort_window_signature(&mut state.signature);
        }

        for (signature, focused) in &mut self.space_focus_history {
            for key in signature.iter_mut() {
                if key == previous {
                    *key = current.clone();
                }
            }
            if focused == previous {
                *focused = current.clone();
            }
            sort_window_signature(signature);
        }

        if self.floating_windows.remove(&previous_persistent) {
            self.floating_windows.insert(current_persistent);
        }
    }

    pub(crate) unsafe fn handle_title_changed(&mut self, element: AXUIElementRef) -> bool {
        let Some(index) = self
            .windows
            .iter()
            .position(|window| ax_elements_equal(window.element, element))
        else {
            return false;
        };
        let Some(raw_title) = ax_string_value(element, "AXTitle") else {
            return false;
        };

        let previous_key = self.windows[index].key();
        let application_name = running_app_name(self.windows[index].pid);
        let title = normalize_window_title(
            &raw_title,
            self.windows[index].bundle_id.as_deref(),
            application_name.as_deref(),
        );
        if self.windows[index].title == title {
            self.refresh_decorations();
            return true;
        }

        self.windows[index].title = title;
        let current_window = self.windows[index].clone();
        let current_key = current_window.key();
        self.replace_window_key_in_state(&previous_key, &current_key);
        if self
            .focused
            .as_ref()
            .is_some_and(|focused| focused.same_window(&current_window))
        {
            self.focused = Some(current_window);
        }
        self.redraw_overlays_if_visible();
        true
    }

    pub(crate) unsafe fn handle_focus_changed(&mut self, application: AXUIElementRef) -> bool {
        let mut pid = 0;
        if AXUIElementGetPid(application, &mut pid) != 0 || frontmost_application_pid() != Some(pid)
        {
            return false;
        }
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return false;
        }
        let focused_element = copy_focused_window(app);
        CFRelease(app as CFTypeRef);
        if frontmost_application_pid() != Some(pid) {
            if let Some(element) = focused_element {
                CFRelease(element as CFTypeRef);
            }
            self.application_focus_changed();
            return false;
        }
        let Some(focused_element) = focused_element else {
            return false;
        };
        let native_id = native_window_id(focused_element);
        let focused = self
            .windows
            .iter()
            .chain(self.floating_inventory.iter())
            .find(|window| ax_elements_equal(window.element, focused_element))
            .or_else(|| {
                self.windows
                    .iter()
                    .chain(self.floating_inventory.iter())
                    .find(|window| {
                        window.pid == pid && native_id.is_some() && window.window_id == native_id
                    })
            })
            .cloned();
        CFRelease(focused_element as CFTypeRef);

        let Some(focused) = focused else {
            self.native_focused = None;
            crate::companion_motion::confirm_native_focus(None);
            self.decorations.borrow_mut().sync_focus();
            self.redraw_tab_focus_from_cache();
            return false;
        };
        self.native_focused = Some(focused.key());
        crate::companion_motion::confirm_native_focus(focused.window_id);
        if self
            .floating_inventory
            .iter()
            .any(|window| window.same_window(&focused))
        {
            self.focused_is_authoritative = false;
            self.decorations.borrow_mut().sync_focus();
            self.redraw_tab_focus_from_cache();
            self.reconcile_floating_groups();
            return true;
        }
        let changed = !self.focused_is_authoritative
            || self
                .focused
                .as_ref()
                .is_none_or(|current| !current.same_ax_window(&focused));
        self.focused = Some(focused);
        self.focused_is_authoritative = true;
        self.decorations.borrow_mut().sync_focus();
        if changed {
            self.redraw_tab_focus_from_cache();
        }
        true
    }

    /// Workspace activation/deactivation uses cached identity before any AX
    /// discovery. Check the current frontmost PID, not an old queued event PID.
    pub(crate) unsafe fn application_focus_changed(&mut self) {
        let pid = frontmost_application_pid();
        let old_pid = self.native_focused.as_ref().map(|key| key.pid);
        if old_pid.is_some() && old_pid != pid {
            self.native_focused = None;
            self.focused_is_authoritative = false;
            self.decoration_drag = None;
            self.geometry_worker.cancel_pending();
            crate::companion_motion::invalidate_focus();
            self.decorations.borrow_mut().sync_focus();
            self.redraw_tab_focus_from_cache();
        }
    }

    pub(crate) unsafe fn handle_window_destroyed(&mut self, element: AXUIElementRef) {
        let observed_index = self
            .observed_windows
            .iter()
            .position(|observed| ax_elements_equal(observed.element, element));
        let key = observed_index
            .map(|index| self.observed_windows.remove(index).key.clone())
            .or_else(|| {
                self.windows
                    .iter()
                    .find(|window| ax_elements_equal(window.element, element))
                    .map(ManagedWindow::key)
            });
        let Some(key) = key else {
            return;
        };

        // AX objects can be replaced while the native window survives (for example,
        // during a project/title transition). Only release split membership after the
        // corresponding CG window has actually disappeared.
        if key
            .window_id
            .is_none_or(|window_id| cg_window_is_on_screen(key.pid, window_id))
        {
            eprintln!(
                "i3osx: retained split membership for replaced AX window '{}'",
                key.title
            );
            return;
        }

        self.decorations.borrow_mut().remove(&key);
        self.floating_inventory.retain(|w| w.key() != key);
        self.detach_floating_key(&key);

        if self.forget_split_window(&key) {
            self.persist_state();
        }
    }

    fn forget_split_window(&mut self, key: &WindowKey) -> bool {
        let mut changed = remove_key_from_split_forests(&mut self.split_roots, key);
        for state in &mut self.space_split_history {
            changed |= remove_key_from_split_forests(&mut state.roots, key);
            state.signature.retain(|candidate| candidate != key);
        }
        if self
            .pending_split
            .as_ref()
            .is_some_and(|pending| pending.anchor == *key)
        {
            self.pending_split = None;
            changed = true;
        }
        self.tab_order.retain(|candidate| candidate != key);
        let persisted_len = self.persisted_tab_order.len();
        self.persisted_tab_order
            .retain(|persisted| !persisted.matches_runtime(key));
        changed |= self.persisted_tab_order.len() != persisted_len;
        changed
    }

    pub(crate) fn remember_chrome_identities(&mut self) {
        self.chrome_identities = self
            .windows
            .iter()
            .map(|window| ChromeIdentity {
                key: window.key(),
                frame: window.frame,
            })
            .collect();
    }

    pub(crate) unsafe fn menu_bar_state_changed(&mut self) -> bool {
        let screens = screen_infos();
        self.known_screens = screens.clone();
        self.update_menu_bar_frames(&screens)
    }

    pub(crate) fn menu_bar_waiting_to_hide(&self) -> bool {
        self.known_screens
            .iter()
            .zip(&self.menu_bar_frames)
            .any(|(screen, menu_bar)| {
                menu_bar.is_some() && (screen.frame.y - screen.physical_frame.y).abs() < 4.0
            })
    }

    pub(crate) unsafe fn active_space_changed(&mut self) -> u64 {
        self.cancel_split_resize();
        self.decoration_drag = None;
        self.geometry_worker.cancel_pending();
        // Companion NSWindows are Space-local. Recreate them on the destination
        // rather than retaining a surface bound to its owner's previous Space.
        self.decorations.borrow_mut().clear();
        let signature = window_set_signature(&self.windows);
        let focused = self.focused.clone();
        if self.focused_is_authoritative {
            self.remember_space_focus(&signature, focused.as_ref());
        }
        self.remember_space_splits(&signature);
        self.external_window_drag.finish_settlement();
        self.space_change_pending = true;
        self.space_overlay_suppressed = true;
        self.space_change_generation = self.space_change_generation.wrapping_add(1);
        self.suspend_overlay_input();
        self.space_change_generation
    }

    pub(crate) fn pending_fullscreen_space_change_generation(&self) -> Option<u64> {
        (self.space_change_pending && self.fullscreen_overlay_suppressed)
            .then_some(self.space_change_generation)
    }

    pub(crate) unsafe fn finish_active_space_change_if_ready(&mut self, generation: u64) {
        if generation != self.space_change_generation
            || !self.space_change_pending
            || !self.fullscreen_overlay_suppressed
        {
            return;
        }

        let Some(focused) = discover_frontmost_window() else {
            return;
        };
        let focused_fullscreen = ax_bool(focused.element, "AXFullScreen");
        let focused_key = focused.key();
        if !should_finish_fullscreen_space_change(
            generation,
            self.space_change_generation,
            self.space_change_pending,
            self.fullscreen_overlay_suppressed,
            focused_fullscreen,
            self.fullscreen_overlay_origin.as_ref(),
            Some(&focused_key),
            true,
        ) {
            return;
        }

        let (tiled, floating) = discover_window_inventory(&self.config, &self.floating_windows);
        let managed = tiled
            .iter()
            .chain(&floating)
            .any(|window| window.same_window(&focused));
        if managed {
            self.finish_active_space_change(generation);
        }
    }

    pub(crate) unsafe fn finish_active_space_change(&mut self, generation: u64) {
        if generation != self.space_change_generation {
            return;
        }
        self.space_overlay_suppressed = false;
        self.fullscreen_overlay_suppressed = false;
        self.fullscreen_overlay_origin = None;
        self.refresh();
        if !self.fullscreen_overlay_suppressed {
            self.space_change_generation = self.space_change_generation.wrapping_add(1);
        }
    }

    pub(crate) unsafe fn suspend_overlay_input(&self) {
        self.decorations.borrow().hide();
        for overlay in &self.overlays {
            overlay.suspend_input();
        }
    }

    pub(crate) unsafe fn hide_overlays(&self) {
        self.decorations.borrow().hide();
        for overlay in &self.overlays {
            overlay.hide();
        }
    }

    pub(crate) fn begin_screen_parameters_change(&mut self) {
        self.decorations.borrow_mut().clear();
        self.overlays.clear();
        self.menu_bar_frames.clear();
        self.frame_transitions.clear();
        eprintln!("i3osx: rebuilding layout and tab overlays after display topology change");
    }

    pub(crate) fn screen_topology_settlement_blocked(&self) -> bool {
        self.split_resize_session.is_some()
            || self.external_window_drag.enforcement_suspended()
            || self.space_overlay_suppressed
            || self.fullscreen_overlay_suppressed
    }

    pub(crate) unsafe fn update_menu_bar_frames(&mut self, screens: &[ScreenInfo]) -> bool {
        let frames: Vec<Option<Frame>> = screens
            .iter()
            .copied()
            .map(|screen| active_menu_bar_frame_for_screen(screen))
            .collect();
        if same_optional_frames(&frames, &self.menu_bar_frames) {
            return false;
        }
        self.menu_bar_frames = frames;
        true
    }

    pub(crate) fn remember_space_focus(
        &mut self,
        signature: &[WindowKey],
        focused: Option<&ManagedWindow>,
    ) {
        let Some(focused) = focused else {
            return;
        };
        let focused_key = focused.key();
        if signature.is_empty() || !signature.contains(&focused_key) {
            return;
        }

        if let Some((_, remembered)) = self
            .space_focus_history
            .iter_mut()
            .find(|(known, _)| known == signature)
        {
            *remembered = focused_key;
            return;
        }

        self.space_focus_history
            .push((signature.to_vec(), focused_key));
        if self.space_focus_history.len() > 32 {
            self.space_focus_history.remove(0);
        }
    }

    pub(crate) fn recall_space_focus(&self, signature: &[WindowKey]) -> Option<ManagedWindow> {
        let remembered = self
            .space_focus_history
            .iter()
            .rev()
            .find(|(known, _)| known == signature)
            .map(|(_, focused)| focused)?;
        self.windows
            .iter()
            .find(|window| window.key() == *remembered)
            .cloned()
    }

    pub(crate) fn remember_space_splits(&mut self, signature: &[WindowKey]) {
        if signature.is_empty() {
            return;
        }

        if let Some(state) = self
            .space_split_history
            .iter_mut()
            .find(|state| state.signature == signature)
        {
            state.roots = self.split_roots.clone();
            return;
        }

        self.space_split_history.push(SpaceSplitState {
            signature: signature.to_vec(),
            roots: self.split_roots.clone(),
        });
        if self.space_split_history.len() > 32 {
            self.space_split_history.remove(0);
        }
    }

    pub(crate) unsafe fn remove_ax_observers_for_terminated_apps(&mut self) {
        let running_pids = running_application_pids();
        let terminated_split_keys: HashSet<WindowKey> = self
            .split_roots
            .iter()
            .flatten()
            .chain(
                self.space_split_history
                    .iter()
                    .flat_map(|state| state.roots.iter().flatten()),
            )
            .flat_map(split_tree_leaf_keys)
            .filter(|key| !running_pids.contains(&key.pid))
            .collect();
        let mut split_state_changed = false;
        for key in terminated_split_keys {
            split_state_changed |= self.forget_split_window(&key);
        }
        if split_state_changed {
            self.persist_state();
        }

        self.ax_observers.retain(|(pid, observer)| {
            if running_pids.contains(pid) {
                return true;
            }

            let source = AXObserverGetRunLoopSource(*observer);
            if !source.is_null() {
                CFRunLoopRemoveSource(CFRunLoopGetMain(), source, kCFRunLoopDefaultMode);
            }
            CFRelease(*observer as CFTypeRef);
            self.observed_pids.remove(pid);
            false
        });
        self.observed_windows
            .retain(|observed| running_pids.contains(&observed.key.pid));
    }

    /// Attaches the application-level AX observer (window creation, focus, hide/show)
    /// for a pid. Returns whether the pid is observed afterwards; a launching app that
    /// has not registered with the accessibility server yet reports `false` so callers
    /// can retry shortly.
    pub(crate) unsafe fn ensure_app_observer(&mut self, pid: pid_t) -> bool {
        if self.observed_pids.contains(&pid) {
            return true;
        }

        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return false;
        }

        let mut attached = false;
        let mut observer: AXObserverRef = ptr::null();
        if AXObserverCreate(pid, ax_observer_callback, &mut observer) == 0 && !observer.is_null() {
            let mut registered = false;
            for notification in [
                "AXFocusedWindowChanged",
                "AXMainWindowChanged",
                "AXFocusedUIElementChanged",
                "AXWindowCreated",
                "AXApplicationHidden",
                "AXApplicationShown",
                "AXWindowMiniaturized",
                "AXWindowDeminiaturized",
            ] {
                registered |= AXObserverAddNotification(
                    observer,
                    app,
                    ax_string(notification),
                    ptr::null_mut(),
                ) == 0;
            }

            if registered {
                let source = AXObserverGetRunLoopSource(observer);
                if !source.is_null() {
                    CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopDefaultMode);
                }
                self.ax_observers.push((pid, observer));
                self.observed_pids.insert(pid);
                attached = true;
            } else {
                CFRelease(observer as CFTypeRef);
            }
        }

        CFRelease(app as CFTypeRef);
        attached
    }

    pub(crate) unsafe fn ensure_ax_observers(&mut self) {
        let pids: HashSet<pid_t> = self
            .windows
            .iter()
            .chain(&self.floating_inventory)
            .map(|window| window.pid)
            .collect();
        for pid in pids {
            self.ensure_app_observer(pid);
        }

        for window in self.windows.iter().chain(&self.floating_inventory) {
            let key = window.key();
            if self
                .observed_windows
                .iter()
                .any(|observed| ax_elements_equal(observed.element, window.element))
            {
                continue;
            }
            let Some((_, observer)) = self.ax_observers.iter().find(|(pid, _)| *pid == window.pid)
            else {
                continue;
            };

            let mut registered = false;
            for notification in [
                "AXUIElementDestroyed",
                "AXWindowMoved",
                "AXWindowResized",
                "AXTitleChanged",
                "AXWindowMiniaturized",
                "AXWindowDeminiaturized",
                "AXLayoutChanged",
                "AXSelectedChildrenChanged",
            ] {
                registered |= AXObserverAddNotification(
                    *observer,
                    window.element,
                    ax_string(notification),
                    ptr::null_mut(),
                ) == 0;
            }
            if registered {
                self.observed_windows
                    .push(ObservedWindowIdentity::new(window.element, key));
            }
        }
    }

    pub(crate) fn persist_state(&mut self) {
        sync_persisted_order(&mut self.persisted_tab_order, &self.tab_order);
        let split_forests: Vec<Vec<PersistentSplitNode>> = self
            .split_roots
            .iter()
            .map(|forest| forest.iter().map(persistent_split_node).collect())
            .collect();
        let state = PersistentState {
            floating: self.floating_windows.iter().cloned().collect(),
            tab_order: self.persisted_tab_order.clone(),
            split_roots: Vec::new(),
            split_forests: split_forests.clone(),
            floating_groups: self
                .floating_groups
                .iter()
                .map(|g| g.members.clone())
                .collect(),
        };
        self.persisted_split_forests = split_forests;
        save_state(&state);
    }

    pub(crate) unsafe fn reload_config(&mut self) {
        self.config = load_config();
        self.corners
            .reconcile(self.config.decorations.square_client_corners);
        self.decorations.borrow_mut().clear();
        self.bottom_padding = crate::spacebar::reload();
        eprintln!("i3osx: reloaded config from {}", config_path().display());
    }

    pub(crate) unsafe fn dump_window_diagnostics(&self) {
        for line in self.decorations.borrow().describe() {
            eprintln!("i3osx: {line}");
        }
        for window in &self.floating_inventory {
            eprintln!(
                "i3osx: floating owner pid={} id={:?} title={:?} frame={:?}",
                window.pid, window.window_id, window.title, window.frame
            );
        }
        let screens = screen_infos();
        let groups = build_screen_groups(&screens, &self.windows);
        eprintln!(
            "i3osx: window diagnostics begin (managed={})",
            self.windows.len()
        );

        for (window_index, window) in self.windows.iter().enumerate() {
            let group_index = groups
                .iter()
                .position(|group| group.contains(&window_index))
                .unwrap_or(0);
            let group = groups.get(group_index).map(Vec::as_slice).unwrap_or(&[]);
            let split_roots = self
                .split_roots
                .get(group_index)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let tab_sequence = focus_sequence_for_group(group, &self.windows, split_roots);
            let tab_index = tab_sequence.iter().position(|&index| index == window_index);
            let split_membership =
                split_root_containing(split_roots, &window.key()).and_then(|root| {
                    let leaves = split_tree_leaf_keys(root);
                    leaves
                        .iter()
                        .position(|key| *key == window.key())
                        .map(|leaf_index| {
                            format!("group={} leaf={}/{}", group_index, leaf_index, leaves.len())
                        })
                });
            let ax_identifier = ax_string_value(window.element, "AXIdentifier");
            let ax_role = ax_string_value(window.element, "AXRole");
            let ax_subrole = ax_string_value(window.element, "AXSubrole");
            let floating = self.floating_windows.contains(&window.key().persistent());
            let focused = self
                .focused
                .as_ref()
                .is_some_and(|focused| window.same_window(focused));

            eprintln!(
                "i3osx: window[{window_index}] pid={} bundle_id={:?} cg_window_id={:?} ax_identifier={:?} title={:?} frame={{x:{:.1}, y:{:.1}, width:{:.1}, height:{:.1}}} ax_role={:?} ax_subrole={:?} tab={{group:{}, index:{:?}, count:{}}} split={:?} floating={} focused={}",
                window.pid,
                window.bundle_id,
                window.window_id,
                ax_identifier,
                window.title,
                window.frame.x,
                window.frame.y,
                window.frame.width,
                window.frame.height,
                ax_role,
                ax_subrole,
                group_index,
                tab_index,
                tab_sequence.len(),
                split_membership,
                floating,
                focused,
            );
        }

        eprintln!("i3osx: window diagnostics end");
    }

    pub(crate) unsafe fn stop_management(&mut self) {
        self.decoration_drag = None;
        self.geometry_worker.cancel_pending();
        self.decorations.borrow_mut().clear();
        self.corners.restore();
        self.cancel_split_resize();
        self.paused = true;
        crate::spacebar::hide_panels();
        self.hide_overlays();
        eprintln!("i3osx: stopped window management");
    }

    pub(crate) fn reconcile_tab_order(&mut self) {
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
            if !self
                .persisted_tab_order
                .iter()
                .any(|persisted| persisted.matches_runtime(&window.key()))
            {
                self.persisted_tab_order.push(window.key().persistent());
            }
        }

        self.tab_order.sort_by_key(|key| {
            self.persisted_tab_order
                .iter()
                .position(|persisted| persisted.matches_runtime(key))
                .unwrap_or(usize::MAX)
        });

        // Safety net: entries are normally pruned as soon as a window is confirmed destroyed
        // (see forget_split_window), but a crashed app can skip that notification. Cap the
        // list so a slow leak there can't make every future reconciliation pass O(session
        // window churn) instead of O(current window count).
        const MAX_PERSISTED_TAB_ORDER: usize = 256;
        if self.persisted_tab_order.len() > MAX_PERSISTED_TAB_ORDER {
            let mut overflow = self.persisted_tab_order.len() - MAX_PERSISTED_TAB_ORDER;
            self.persisted_tab_order.retain(|persisted| {
                let is_active = current_keys
                    .iter()
                    .any(|key| persisted.matches_runtime(key));
                if is_active || overflow == 0 {
                    true
                } else {
                    overflow -= 1;
                    false
                }
            });
        }

        self.windows.sort_by_key(|window| {
            self.tab_order
                .iter()
                .position(|key| *key == window.key())
                .unwrap_or(usize::MAX)
        });
    }

    pub(crate) fn ensure_split_root_count(&mut self, count: usize) {
        if !self.persisted_split_forests.is_empty() {
            while self.split_roots.len() < self.persisted_split_forests.len() {
                self.split_roots.push(Vec::new());
            }
            for (screen_index, persisted_roots) in self.persisted_split_forests.iter().enumerate() {
                for persisted_root in persisted_roots {
                    let Some(root) =
                        runtime_split_node(persisted_root, &self.windows).and_then(|root| {
                            let valid_keys = split_tree_keys(&root);
                            prune_split_root(root, &valid_keys)
                        })
                    else {
                        continue;
                    };
                    let root_keys = split_tree_keys(&root);
                    let already_restored = self.split_roots[screen_index]
                        .iter()
                        .any(|existing| !split_tree_keys(existing).is_disjoint(&root_keys));
                    if !already_restored {
                        self.split_roots[screen_index].push(root);
                    }
                }
            }
        }

        while self.split_roots.len() < count {
            self.split_roots.push(Vec::new());
        }

        if count == 0 {
            self.split_roots.clear();
            return;
        }

        if self.split_roots.len() > count {
            let extras: Vec<Vec<SplitNode>> = self.split_roots.drain(count..).collect();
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
            let had_extras = extras.iter().any(|forest| !forest.is_empty());
            self.split_roots[target].extend(extras.into_iter().flatten());
            if had_extras {
                self.persist_state();
            }
        }
    }

    fn prune_disconnected_overlays(&mut self, screens: &[ScreenInfo]) {
        let display_ids: HashSet<u32> = screens.iter().map(|screen| screen.display_id).collect();
        let mut identities = HashSet::new();
        self.overlays.retain(|overlay| {
            display_ids.contains(&overlay.display_id()) && identities.insert(overlay.identity())
        });
    }

    pub(crate) unsafe fn ensure_active_overlays(&mut self, screens: &[ScreenInfo]) {
        self.prune_disconnected_overlays(screens);
        for screen in screens {
            let Some(space_id) = current_space_id(screen.display_id) else {
                continue;
            };
            if !self
                .overlays
                .iter()
                .any(|overlay| overlay.belongs_to(screen.display_id, space_id))
            {
                self.overlays
                    .push(TabOverlay::new(screen.display_id, space_id));
            }
        }
    }

    unsafe fn raise_split_tree_windows(&self, root: &SplitNode) {
        let window_keys = split_tree_leaf_keys(root);
        let split_keys: HashSet<WindowKey> = window_keys.iter().cloned().collect();
        let focused_key = self.focused.as_ref().map(ManagedWindow::key);
        let keys = split_restack_order(&window_keys, &split_keys, focused_key.as_ref());
        let mut window_server_update = None;

        for key in keys {
            let Some(window_id) = self
                .windows
                .iter()
                .find(|window| window.key() == key)
                .and_then(|window| window.window_id)
            else {
                continue;
            };
            if window_server_update.is_none() {
                window_server_update = Some(WindowServerUpdateGuard::new());
            }
            if !order_window_front_without_focus(window_id) {
                eprintln!(
                    "i3osx: WindowServer ordering failed for split window '{}' id={}",
                    key.title, window_id
                );
            }
        }
    }

    pub(crate) unsafe fn apply_layout(&mut self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        if self.external_window_drag.enforcement_suspended() {
            return;
        }

        let focused_key = self.focused.as_ref().map(ManagedWindow::key);
        let mut verification_needed = false;
        let mut window_server_update = None;
        let mut roots_to_raise = Vec::new();

        for (screen_index, group) in groups.iter().enumerate() {
            if group.is_empty() {
                continue;
            }

            let outer = frame_with_bottom_padding(screens[screen_index].frame, self.bottom_padding);
            let roots = self
                .split_roots
                .get(screen_index)
                .cloned()
                .unwrap_or_default();
            let split_keys = split_forest_keys(&roots);
            let base_content = content_frame_below_tabs(outer, 1);

            for &window_index in group {
                if !split_keys.contains(&self.windows[window_index].key()) {
                    verification_needed |= apply_managed_frame(
                        &mut self.windows[window_index],
                        base_content,
                        &mut self.frame_transitions,
                        &mut window_server_update,
                        false,
                    );
                }
            }

            for root in &roots {
                let split_content =
                    content_frame_below_tabs(outer, active_split_tab_rows(root, true));
                for (key, frame) in active_split_placements(root, split_content, true) {
                    if let Some(window) = self.windows.iter_mut().find(|window| window.key() == key)
                    {
                        verification_needed |= apply_managed_frame(
                            window,
                            frame,
                            &mut self.frame_transitions,
                            &mut window_server_update,
                            false,
                        );
                    }
                }
            }

            if self.focused_is_authoritative
                && let Some(active_root) = focused_key
                    .as_ref()
                    .and_then(|key| split_root_containing(&roots, key))
            {
                roots_to_raise.push(active_root.clone());
            }
        }

        drop(window_server_update);
        let verification_needed = verification_needed && self.observe_frame_transitions();
        for root in &roots_to_raise {
            self.raise_split_tree_windows(root);
        }
        if verification_needed {
            self.schedule_frame_verification();
        }
    }

    pub(crate) unsafe fn begin_split_resize(
        &mut self,
        cursor: (f64, f64),
        interaction_owner: Option<u32>,
    ) -> bool {
        if self.paused || self.external_window_drag.enforcement_suspended() {
            return false;
        }
        self.cancel_split_resize();

        let screens = screen_infos();
        let groups = build_screen_groups(&screens, &self.windows);
        // A remembered tiled selection may be underneath a floating resize.
        // Only the actual pointer recipient can start a split-divider session.
        let Some(interacted_key) = self
            .windows
            .iter()
            .find(|w| w.window_id.is_some() && w.window_id == interaction_owner)
            .map(ManagedWindow::key)
        else {
            return false;
        };

        for (screen_index, group) in groups.iter().enumerate() {
            if group.is_empty() {
                continue;
            }
            let Some((root_index, root)) = self.split_roots.get(screen_index).and_then(|roots| {
                roots
                    .iter()
                    .enumerate()
                    .find(|(_, root)| split_tree_keys(root).contains(&interacted_key))
            }) else {
                continue;
            };

            let outer = frame_with_bottom_padding(screens[screen_index].frame, self.bottom_padding);
            let split_frame = content_frame_below_tabs(outer, active_split_tab_rows(root, true));
            let Some(divider) = split_divider_at_cursor(root, cursor, split_frame, 6.0) else {
                continue;
            };

            let peer_frames = active_split_placements(root, split_frame, true)
                .into_iter()
                .collect();
            self.split_resize_session = Some(SplitResizeSession {
                screen_index,
                root_index,
                divider,
                split_frame,
                preview_root: root.clone(),
                dragged_key: None,
                peer_keys: HashSet::new(),
                peer_frames,
                shrink_stall_samples: 0,
                resize_limit: None,
            });
            return true;
        }

        false
    }

    pub(crate) unsafe fn update_split_resize(&mut self, cursor: (f64, f64)) -> bool {
        let Some(session) = self.split_resize_session.as_mut() else {
            return false;
        };
        let Some(dragged_key) = session.dragged_key.clone() else {
            return true;
        };
        let (effective_cursor, persistent_limit_active) = match session.resize_limit {
            Some(limit) => match limit.clamp(cursor) {
                Some(capped) => (capped, true),
                None => {
                    session.resize_limit = None;
                    session.shrink_stall_samples = 0;
                    (cursor, false)
                }
            },
            None => (cursor, false),
        };
        let _ = update_split_divider_from_cursor(
            &mut session.preview_root,
            &session.divider,
            effective_cursor,
            session.split_frame,
        );

        let screen_index = session.screen_index;
        let placements = active_split_placements(&session.preview_root, session.split_frame, true);
        let peer_updates: Vec<(WindowKey, AXUIElementRef, Frame, Frame)> =
            if persistent_limit_active {
                Vec::new()
            } else {
                placements
                    .iter()
                    .filter(|(key, _)| session.peer_keys.contains(key))
                    .filter_map(|(key, target)| {
                        let current = session.peer_frames.get(key).copied()?;
                        if !frame_needs_update(current, *target) {
                            return None;
                        }
                        let element = self
                            .windows
                            .iter()
                            .find(|window| window.key() == *key)
                            .map(|window| window.element)?;
                        Some((key.clone(), element, current, *target))
                    })
                    .collect()
            };

        let mut write_results = Vec::with_capacity(peer_updates.len());
        let mut window_server_update = None;
        for (key, element, current, target) in peer_updates {
            if window_server_update.is_none() {
                window_server_update = Some(WindowServerUpdateGuard::new());
            }
            let _ = set_ax_frame_from_current(element, current, target);
            write_results.push((key, element, current, target));
        }
        drop(window_server_update);

        let mut peer_shrink_incomplete = false;
        let mut peer_shrink_stalled = false;
        let mut observed_peer_frames = Vec::with_capacity(write_results.len());
        for (key, element, current, target) in write_results {
            let observed = ax_frame(element).unwrap_or(current);
            if frame_is_shrinking(current, target) {
                peer_shrink_incomplete |= frame_shrink_incomplete(current, target, observed);
                peer_shrink_stalled |= frame_shrink_stalled(current, target, observed);
            }
            observed_peer_frames.push((key, observed));
        }

        let (capped, capped_placements, fractions) = {
            let session = self
                .split_resize_session
                .as_mut()
                .expect("split resize session should remain active");
            for (key, observed) in observed_peer_frames {
                session.peer_frames.insert(key, observed);
            }

            let capped = if persistent_limit_active {
                true
            } else if peer_shrink_incomplete {
                let opposite_frames: Vec<(WindowKey, Frame)> = session
                    .peer_frames
                    .iter()
                    .filter(|(key, _)| session.peer_keys.contains(*key))
                    .map(|(key, frame)| (key.clone(), *frame))
                    .collect();
                let observed_cursor = split_divider_cursor_from_opposite_frames(
                    &session.preview_root,
                    &session.divider,
                    &dragged_key,
                    &opposite_frames,
                    session.split_frame,
                    cursor,
                );
                if let Some(observed_cursor) = observed_cursor {
                    let _ = update_split_divider_from_cursor(
                        &mut session.preview_root,
                        &session.divider,
                        observed_cursor,
                        session.split_frame,
                    );
                    if peer_shrink_stalled {
                        session.shrink_stall_samples =
                            session.shrink_stall_samples.saturating_add(1);
                        if session.shrink_stall_samples >= 2 {
                            session.resize_limit =
                                SplitResizeLimit::between(cursor, observed_cursor);
                        }
                    } else {
                        session.shrink_stall_samples = 0;
                    }
                    true
                } else {
                    false
                }
            } else {
                session.shrink_stall_samples = 0;
                false
            };
            let placements =
                active_split_placements(&session.preview_root, session.split_frame, true);
            (
                capped,
                placements,
                split_tree_leaf_fractions(&session.preview_root),
            )
        };

        if capped {
            let peer_keys = self
                .split_resize_session
                .as_ref()
                .map(|session| session.peer_keys.clone())
                .unwrap_or_default();
            let mut corrections: Vec<(WindowKey, AXUIElementRef, Frame, Frame)> = capped_placements
                .iter()
                .filter(|(key, _)| peer_keys.contains(key) || *key == dragged_key)
                .filter_map(|(key, target)| {
                    let window = self.windows.iter().find(|window| window.key() == *key)?;
                    let current = ax_frame(window.element)?;
                    frame_needs_update(current, *target).then_some((
                        key.clone(),
                        window.element,
                        current,
                        *target,
                    ))
                })
                .collect();
            corrections.sort_by_key(|(key, _, _, _)| *key == dragged_key);

            let mut window_server_update = None;
            let mut corrected_peers = Vec::new();
            for (key, element, current, target) in corrections {
                if window_server_update.is_none() {
                    window_server_update = Some(WindowServerUpdateGuard::new());
                }
                if set_ax_frame_from_current(element, current, target) && key != dragged_key {
                    corrected_peers.push((key, element));
                }
            }
            drop(window_server_update);
            if let Some(session) = self.split_resize_session.as_mut() {
                for (key, element) in corrected_peers {
                    if let Some(observed) = ax_frame(element) {
                        session.peer_frames.insert(key, observed);
                    }
                }
            }
        }

        if let Some(screen) = self.known_screens.get(screen_index)
            && let Some(space_id) = current_space_id(screen.display_id)
            && let Some(overlay) = self
                .overlays
                .iter()
                .find(|overlay| overlay.belongs_to(screen.display_id, space_id))
        {
            overlay.update_split_preview(&fractions);
        }
        true
    }

    pub(crate) unsafe fn end_split_resize(&mut self, cursor: (f64, f64)) -> bool {
        if self.split_resize_session.is_none() {
            return false;
        }
        self.update_split_resize(cursor);
        let Some(session) = self.split_resize_session.take() else {
            return false;
        };
        let Some(root) = self
            .split_roots
            .get_mut(session.screen_index)
            .and_then(|roots| roots.get_mut(session.root_index))
        else {
            return false;
        };
        *root = session.preview_root;
        let placements = active_split_placements(root, session.split_frame, true);
        let mut verification_needed = false;
        let mut window_server_update = None;
        for (key, frame) in placements {
            if let Some(window) = self.windows.iter_mut().find(|window| window.key() == key) {
                window.frame = ax_frame(window.element).unwrap_or(Frame {
                    x: f64::NAN,
                    y: f64::NAN,
                    width: f64::NAN,
                    height: f64::NAN,
                });
                verification_needed |= apply_managed_frame(
                    window,
                    frame,
                    &mut self.frame_transitions,
                    &mut window_server_update,
                    true,
                );
            }
        }
        drop(window_server_update);
        let verification_needed = verification_needed && self.observe_frame_transitions();
        if verification_needed {
            self.schedule_frame_verification();
        }

        self.persist_state();
        true
    }

    pub(crate) unsafe fn cancel_split_resize(&mut self) -> bool {
        let Some(session) = self.split_resize_session.take() else {
            return false;
        };
        let Some(root) = self
            .split_roots
            .get(session.screen_index)
            .and_then(|roots| roots.get(session.root_index))
        else {
            return true;
        };
        let placements: Vec<(WindowKey, Frame)> =
            active_split_placements(root, session.split_frame, true)
                .into_iter()
                .filter(|(key, _)| session.peer_keys.contains(key))
                .collect();
        let mut window_server_update = None;
        for (key, target) in placements {
            let Some(current) = session.peer_frames.get(&key).copied() else {
                continue;
            };
            let Some(window) = self.windows.iter().find(|window| window.key() == key) else {
                continue;
            };
            if !frame_needs_update(current, target) {
                continue;
            }
            if window_server_update.is_none() {
                window_server_update = Some(WindowServerUpdateGuard::new());
            }
            let _ = set_ax_frame_from_current(window.element, current, target);
        }
        true
    }

    pub(crate) fn split_resize_active(&self) -> bool {
        self.split_resize_session.is_some()
    }

    pub(crate) fn external_window_drag_active(&self) -> bool {
        self.external_window_drag.active
    }

    pub(crate) fn begin_external_window_drag(&mut self) -> bool {
        if self.split_resize_session.is_some() || !self.external_window_drag.begin() {
            return false;
        }
        self.frame_transitions.clear();
        true
    }

    pub(crate) fn observe_external_window_drag_geometry(&mut self) {
        self.external_window_drag.observe_geometry();
    }

    pub(crate) fn end_external_window_drag(&mut self) -> Option<bool> {
        self.external_window_drag.end()
    }

    pub(crate) fn external_window_drag_settlement_pending(&self) -> bool {
        self.external_window_drag.settlement_pending
    }

    pub(crate) fn finish_external_window_drag_settlement(&mut self) -> bool {
        self.external_window_drag.finish_settlement()
    }

    pub(crate) unsafe fn finish_external_window_drag_settlement_if_geometry_changed(
        &mut self,
    ) -> bool {
        self.external_window_drag.settlement_pending
            && managed_cg_geometry_changed(&self.windows)
            && self.external_window_drag.finish_settlement()
    }

    pub(crate) unsafe fn confirm_split_resize_dragged_window(&mut self, element: AXUIElementRef) {
        let Some(key) = self
            .windows
            .iter()
            .find(|window| ax_elements_equal(window.element, element))
            .map(ManagedWindow::key)
        else {
            return;
        };
        let Some(session) = self.split_resize_session.as_mut() else {
            return;
        };
        if session.dragged_key.is_some() {
            return;
        }
        let Some(initial) = session.peer_frames.get(&key).copied() else {
            return;
        };
        let Some(observed) = ax_frame(element) else {
            return;
        };
        if !frame_needs_update(initial, observed) {
            return;
        }
        let Some(peer_keys) =
            split_divider_opposite_keys(&session.preview_root, &session.divider, &key)
        else {
            return;
        };
        session.dragged_key = Some(key);
        session.peer_keys = peer_keys.into_iter().collect();
        session
            .peer_frames
            .retain(|peer_key, _| session.peer_keys.contains(peer_key));
    }

    pub(crate) unsafe fn geometry_notification_matches_cached(
        &mut self,
        element: AXUIElementRef,
    ) -> bool {
        if let Some(window) = self
            .floating_inventory
            .iter_mut()
            .find(|w| ax_elements_equal(w.element, element))
        {
            if let Some(frame) = ax_frame(element) {
                window.frame = frame;
            }
            self.refresh_decorations();
            return true;
        }
        let Some(window_index) = self
            .windows
            .iter()
            .position(|window| ax_elements_equal(window.element, element))
        else {
            return false;
        };
        let key = self.windows[window_index].key();
        let Some(observed) = ax_frame(element) else {
            return false;
        };
        let previous = self.windows[window_index].frame;
        self.windows[window_index].frame = observed;

        if let Some(transition) = self.frame_transitions.get(&key).copied() {
            if frame_transition_reached_target(observed, transition) {
                self.frame_transitions.remove(&key);
            } else {
                // A native geometry notification is evidence that the application made progress.
                // Give the persistent target a fresh bounded reconciliation pass.
                if frame_needs_update(observed, previous)
                    && let Some(transition) = self.frame_transitions.get_mut(&key)
                {
                    transition.attempts = 0;
                }
                self.schedule_frame_verification();
            }
            return true;
        }

        !frame_needs_update(observed, previous)
    }

    unsafe fn observe_frame_transitions(&mut self) -> bool {
        let pending: Vec<WindowKey> = self.frame_transitions.keys().cloned().collect();
        for key in pending {
            let Some(window) = self.windows.iter_mut().find(|window| window.key() == key) else {
                self.frame_transitions.remove(&key);
                continue;
            };
            let Some(observed) = ax_frame(window.element) else {
                continue;
            };
            window.frame = observed;
            if self
                .frame_transitions
                .get(&key)
                .is_some_and(|transition| frame_transition_reached_target(observed, *transition))
            {
                self.frame_transitions.remove(&key);
            }
        }
        !self.frame_transitions.is_empty()
    }

    pub(crate) unsafe fn verify_frame_transitions(&mut self) {
        if self.split_resize_session.is_some()
            || self.external_window_drag.enforcement_suspended()
            || self.frame_transitions.is_empty()
        {
            return;
        }
        if !self.observe_frame_transitions() {
            return;
        }

        let pending: Vec<(WindowKey, Frame)> = self
            .frame_transitions
            .iter()
            .map(|(key, transition)| (key.clone(), transition.target))
            .collect();
        let mut verification_needed = false;
        let mut window_server_update = None;

        for (key, target) in pending {
            let Some(window) = self.windows.iter_mut().find(|window| window.key() == key) else {
                self.frame_transitions.remove(&key);
                continue;
            };
            if frame_needs_update(window.frame, target) {
                verification_needed |= apply_managed_frame(
                    window,
                    target,
                    &mut self.frame_transitions,
                    &mut window_server_update,
                    false,
                );
            } else {
                self.frame_transitions.remove(&key);
            }
        }

        drop(window_server_update);
        let verification_needed = verification_needed && self.observe_frame_transitions();
        if verification_needed {
            self.schedule_frame_verification();
        }
    }

    unsafe fn schedule_frame_verification(&self) {
        if let Some(delay) = next_frame_verification_delay(&self.frame_transitions) {
            crate::events::schedule_frame_verification_after(delay);
        }
    }

    unsafe fn apply_current_layout_and_overlays(&mut self) {
        let screens = screen_infos();
        let groups = build_screen_groups(&screens, &self.windows);
        self.apply_layout(&screens, &groups);
        self.update_overlays_if_visible(&screens, &groups);
    }

    unsafe fn update_overlays_if_visible(&mut self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        if overlay_refresh_action(
            self.paused,
            self.space_overlay_suppressed,
            self.fullscreen_overlay_suppressed,
            false,
        ) != OverlayRefreshAction::Update
        {
            return;
        }
        self.ensure_active_overlays(screens);
        self.update_overlays(screens, groups);
    }

    pub(crate) unsafe fn redraw_overlays_if_visible(&mut self) {
        if overlay_refresh_action(
            self.paused,
            self.space_overlay_suppressed,
            self.fullscreen_overlay_suppressed,
            false,
        ) != OverlayRefreshAction::Update
        {
            return;
        }

        let screens = screen_infos();
        self.known_screens = screens.clone();
        self.update_menu_bar_frames(&screens);
        self.ensure_active_overlays(&screens);
        let groups = build_screen_groups(&screens, &self.windows);
        self.update_overlays(&screens, &groups);
    }

    pub(crate) unsafe fn update_overlays(&self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        if crate::mission_control::active() {
            self.hide_overlays();
            return;
        }
        self.refresh_decorations();
        self.update_tab_overlays(screens, groups);
    }

    unsafe fn redraw_tab_focus_from_cache(&self) {
        if self.paused
            || self.space_overlay_suppressed
            || self.fullscreen_overlay_suppressed
            || crate::mission_control::active()
        {
            return;
        }
        let groups = build_screen_groups(&self.known_screens, &self.windows);
        self.update_tab_overlays(&self.known_screens, &groups);
    }

    unsafe fn update_tab_overlays(&self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        let presentation_owner = crate::companion_motion::presentation_owner(
            self.native_focused.as_ref().and_then(|key| key.window_id),
        );
        for (screen_index, screen) in screens.iter().enumerate() {
            let Some(space_id) = current_space_id(screen.display_id) else {
                continue;
            };
            let Some(overlay) = self
                .overlays
                .iter()
                .find(|overlay| overlay.belongs_to(screen.display_id, space_id))
            else {
                continue;
            };
            let split_roots = self
                .split_roots
                .get(screen_index)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let Some(group) = groups.get(screen_index) else {
                if split_roots.is_empty() {
                    overlay.hide_tabs();
                } else {
                    overlay.suspend_input();
                }
                continue;
            };

            let visible_keys: HashSet<WindowKey> = group
                .iter()
                .map(|&index| self.windows[index].key())
                .collect();
            if split_forest_has_completely_missing_root(split_roots, &visible_keys) {
                overlay.suspend_input();
                continue;
            }
            if group.is_empty() {
                overlay.hide_tabs();
                continue;
            }

            let windows: Vec<ManagedWindow> = group
                .iter()
                .map(|&index| self.windows[index].clone())
                .collect();
            if windows.is_empty() {
                overlay.hide_tabs();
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
                focused
                    .and_then(|window| window.window_id)
                    .is_some_and(|id| Some(id) == presentation_owner),
                frame_with_bottom_padding(screen.frame, self.bottom_padding),
                self.menu_bar_frames.get(screen_index).copied().flatten(),
                split_roots,
                self.pending_split.as_ref(),
            );
        }
        self.sync_display_chrome_visibility(screens, groups);
    }

    unsafe fn sync_display_chrome_visibility(&self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        for (screen_index, screen) in screens.iter().enumerate() {
            let Some(space_id) = current_space_id(screen.display_id) else {
                continue;
            };
            let Some(overlay) = self
                .overlays
                .iter()
                .find(|overlay| overlay.belongs_to(screen.display_id, space_id))
            else {
                continue;
            };
            let has_managed_windows = groups
                .get(screen_index)
                .is_some_and(|group| !group.is_empty());
            let has_preserved_split = self
                .split_roots
                .get(screen_index)
                .is_some_and(|roots| !roots.is_empty());
            if !has_managed_windows && !has_preserved_split {
                overlay.hide_tabs();
            }
        }
        crate::spacebar::show_panels();
    }

    pub(crate) unsafe fn focus_left(&mut self) {
        self.focus_offset(-1);
    }

    pub(crate) unsafe fn focus_right(&mut self) {
        self.focus_offset(1);
    }

    pub(crate) unsafe fn move_left(&mut self) {
        self.move_offset(-1);
    }

    pub(crate) unsafe fn move_right(&mut self) {
        self.move_offset(1);
    }

    pub(crate) unsafe fn set_split_mode(&mut self, orientation: SplitOrientation) {
        self.cancel_split_resize();
        let Some(anchor) = self.focused.as_ref().map(|window| window.key()) else {
            return;
        };
        self.pending_split = Some(PendingSplit {
            anchor,
            orientation,
        });
        self.last_split_orientation = orientation;
        self.redraw_overlays_if_visible();
        eprintln!("i3osx: pending {:?} split", orientation);
    }

    pub(crate) unsafe fn toggle_split_mode(&mut self) {
        self.set_split_mode(self.last_split_orientation.toggled());
    }

    pub(crate) unsafe fn turn_off_tab_mode(&mut self) {
        self.cancel_split_resize();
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
        let current_focused_key = self.windows[focused_index].key();
        let previous_focused_key = focused.key();
        if let Some(roots) = self.split_roots.get_mut(screen_index)
            && let Some(root_index) = roots.iter().position(|root| {
                let keys = split_tree_keys(root);
                keys.contains(&current_focused_key) || keys.contains(&previous_focused_key)
            })
        {
            roots.remove(root_index);
        }
        self.pending_split = None;
        self.apply_current_layout_and_overlays();
        self.persist_state();
        eprintln!("i3osx: released tab/split tree on current monitor");
    }

    pub(crate) unsafe fn consume_pending_split(
        &mut self,
        screens: &[ScreenInfo],
        groups: &[Vec<usize>],
    ) -> bool {
        let Some(pending) = self.pending_split.clone() else {
            return false;
        };
        let Some(focused) = self.focused.as_ref() else {
            return false;
        };
        let focused_key = focused.key();

        let focused_index = if let Some(index) = self
            .windows
            .iter()
            .position(|window| window.key() == focused_key)
        {
            index
        } else if let Some(index) = self
            .windows
            .iter()
            .position(|window| window.same_window(focused))
        {
            eprintln!("i3osx: resolved focused window by element/window-id after key churn");
            index
        } else if let Some(index) = self
            .windows
            .iter()
            .position(|window| window.matches(focused))
        {
            eprintln!("i3osx: resolved focused window by frame after key churn");
            index
        } else {
            return false;
        };
        let screen_index =
            screen_index_for_frame(screens, self.windows[focused_index].frame).unwrap_or(0);
        let Some(group) = groups.get(screen_index) else {
            return false;
        };
        let focused_key = self.windows[focused_index].key();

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
                return false;
            };
            eprintln!("i3osx: resolved pending split anchor after window-id/title churn");
            self.replace_window_key_in_state(&anchor_key, &resolved_anchor);
            anchor_key = resolved_anchor;
        }

        if focused_key == anchor_key {
            return false;
        }

        insert_split_into_forest(
            &mut self.split_roots[screen_index],
            anchor_key,
            focused_key,
            pending.orientation,
        );
        self.pending_split = None;
        eprintln!(
            "i3osx: inserted focused window into {:?} split",
            pending.orientation
        );
        true
    }

    pub(crate) fn resolve_window_key_in_group(
        &self,
        key: &WindowKey,
        group: &[usize],
    ) -> Option<WindowKey> {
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

    pub(crate) fn reconcile_split_roots(&mut self, groups: &[Vec<usize>]) -> bool {
        let previous_keys: Vec<Vec<Vec<WindowKey>>> = self
            .split_roots
            .iter()
            .map(|roots| roots.iter().map(split_tree_leaf_keys).collect())
            .collect();
        let mut reassigned = vec![Vec::new(); self.split_roots.len().max(groups.len())];

        for (original_screen, root) in self
            .split_roots
            .iter_mut()
            .enumerate()
            .flat_map(|(screen_index, roots)| roots.drain(..).map(move |root| (screen_index, root)))
        {
            let root_keys = split_tree_keys(&root);
            let preferred_key = self
                .focused
                .as_ref()
                .map(ManagedWindow::key)
                .filter(|key| root_keys.contains(key));
            let target_screen = preferred_key
                .into_iter()
                .chain(split_tree_leaf_keys(&root))
                .find_map(|key| self.windows.iter().position(|window| window.key() == key))
                .and_then(|window_index| {
                    groups
                        .iter()
                        .position(|group| group.contains(&window_index))
                })
                .unwrap_or(original_screen)
                .min(reassigned.len().saturating_sub(1));
            if let Some(roots) = reassigned.get_mut(target_screen) {
                roots.push(root);
            }
        }

        self.split_roots = reassigned;
        let current_root_keys: Vec<Vec<Vec<WindowKey>>> = self
            .split_roots
            .iter()
            .map(|roots| roots.iter().map(split_tree_leaf_keys).collect())
            .collect();
        previous_keys != current_root_keys
    }

    pub(crate) unsafe fn toggle_floating(&mut self) {
        self.cancel_split_resize();
        let target = discover_frontmost_window();
        let Some(window) = target else {
            eprintln!("i3osx: no focused window to toggle floating");
            return;
        };

        if window.decoration_only
            || self
                .floating_inventory
                .iter()
                .any(|w| w.decoration_only && w.same_window(&window))
        {
            return;
        }
        let key = window.key().persistent();
        if self.floating_windows.remove(&key) {
            self.detach_floating_key(&window.key());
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

    pub(crate) fn execute_ghostty_toggle(&self) {
        let script = &self.config.general.ghostty_toggle_script;
        match Command::new(script).spawn() {
            Ok(_) => eprintln!("i3osx: executed {}", script),
            Err(error) => eprintln!("i3osx: failed to execute {}: {}", script, error),
        }
    }

    pub(crate) unsafe fn move_offset(&mut self, offset: isize) {
        self.cancel_split_resize();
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
        let root = self.split_roots.get_mut(screen_index).and_then(|roots| {
            roots
                .iter_mut()
                .find(|root| split_tree_keys(root).contains(&focused_key))
        });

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
                self.apply_current_layout_and_overlays();
                self.persist_state();
                return;
            }
        }

        let base_sequence = base_sequence_for_group(
            group,
            &self.windows,
            self.split_roots
                .get(screen_index)
                .map(Vec::as_slice)
                .unwrap_or_default(),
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
        self.apply_current_layout_and_overlays();
        self.persist_state();
        eprintln!(
            "i3osx: moved '{}' {} in base tab bar",
            self.windows[focused_index].title,
            if offset < 0 { "left" } else { "right" }
        );
    }

    pub(crate) unsafe fn focus_offset(&mut self, offset: isize) {
        self.cancel_split_resize();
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
                .map(Vec::as_slice)
                .unwrap_or_default(),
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

    pub(crate) unsafe fn focus_window(&mut self, index: usize) {
        self.cancel_split_resize();
        let window = self.windows[index].clone();
        self.native_focused = Some(window.key());
        self.claim_native_focus(&window);
        self.focused = Some(window);
        self.focused_is_authoritative = true;
        let screens = screen_infos();
        self.ensure_split_root_count(screens.len());
        let groups = build_screen_groups(&screens, &self.windows);
        let signature = window_set_signature(&self.windows);
        let current_focus = self.focused.clone();
        self.remember_space_focus(&signature, current_focus.as_ref());
        let state_changed = self.reconcile_split_roots(&groups);
        let state_changed = self.consume_pending_split(&screens, &groups) || state_changed;
        self.apply_layout(&screens, &groups);
        self.update_overlays_if_visible(&screens, &groups);
        if state_changed {
            self.persist_state();
        }
    }

    pub(crate) unsafe fn claim_native_focus(&self, window: &ManagedWindow) {
        let app = AXUIElementCreateApplication(window.pid);
        if !app.is_null() {
            let _ = AXUIElementSetAttributeValue(
                app,
                ax_string("AXFocusedWindow"),
                window.element as CFTypeRef,
            );
        }
        let _ = AXUIElementSetAttributeValue(
            window.element,
            ax_string("AXMain"),
            kCFBooleanTrue as CFTypeRef,
        );
        activate_app(window.pid);
        if !app.is_null() {
            let _ = AXUIElementSetAttributeValue(
                app,
                ax_string("AXFocusedWindow"),
                window.element as CFTypeRef,
            );
            CFRelease(app as CFTypeRef);
        }
        let _ = AXUIElementSetAttributeValue(
            window.element,
            ax_string("AXFocused"),
            kCFBooleanTrue as CFTypeRef,
        );
        let _ = AXUIElementPerformAction(window.element, ax_string("AXRaise"));
    }
}

unsafe fn apply_managed_frame(
    window: &mut ManagedWindow,
    target: Frame,
    transitions: &mut HashMap<WindowKey, FrameTransition>,
    window_server_update: &mut Option<WindowServerUpdateGuard>,
    restart_stalled_transition: bool,
) -> bool {
    // Newly created windows routinely ignore geometry writes while their opening
    // animation runs, so a short fixed burst of retries silently gave up long before
    // such apps were ready to comply. The budget is spent on an exponential backoff
    // (see frame_transition_retry_delay): immediate follow-ups for responsive apps,
    // then sparser attempts spanning a few seconds, without endlessly fighting apps
    // that refuse the target frame outright.
    const MAX_ATTEMPTS: u8 = 10;

    let key = window.key();
    if !frame_needs_update(window.frame, target) {
        transitions.remove(&key);
        return false;
    }

    let Some(attempts) = next_frame_transition_attempt(
        transitions.get(&key).copied(),
        target,
        MAX_ATTEMPTS,
        restart_stalled_transition,
    ) else {
        return false;
    };

    transitions.insert(key, FrameTransition { target, attempts });
    if window_server_update.is_none() {
        *window_server_update = Some(WindowServerUpdateGuard::new());
    }
    let _managed_write = ManagedAxGeometryWriteGuard::new();
    let _ = set_ax_managed_frame_from_current(window.element, window.frame, target);
    true
}

fn next_frame_transition_attempt(
    transition: Option<FrameTransition>,
    target: Frame,
    max_attempts: u8,
    restart_stalled_transition: bool,
) -> Option<u8> {
    let Some(transition) =
        transition.filter(|transition| !frame_needs_update(transition.target, target))
    else {
        return Some(1);
    };
    if transition.attempts < max_attempts {
        return Some(transition.attempts + 1);
    }
    restart_stalled_transition.then_some(1)
}

fn frame_is_shrinking(current: Frame, target: Frame) -> bool {
    const TOLERANCE: f64 = 0.5;
    target.width < current.width - TOLERANCE || target.height < current.height - TOLERANCE
}

fn frame_shrink_incomplete(current: Frame, target: Frame, observed: Frame) -> bool {
    const TOLERANCE: f64 = 0.5;
    let width_incomplete =
        target.width < current.width - TOLERANCE && observed.width > target.width + TOLERANCE;
    let height_incomplete =
        target.height < current.height - TOLERANCE && observed.height > target.height + TOLERANCE;
    width_incomplete || height_incomplete
}

fn frame_shrink_stalled(current: Frame, target: Frame, observed: Frame) -> bool {
    const TOLERANCE: f64 = 0.5;
    let width_stalled =
        target.width < current.width - TOLERANCE && observed.width >= current.width - TOLERANCE;
    let height_stalled =
        target.height < current.height - TOLERANCE && observed.height >= current.height - TOLERANCE;
    width_stalled || height_stalled
}

fn frame_transition_reached_target(observed: Frame, transition: FrameTransition) -> bool {
    !frame_needs_update(observed, transition.target)
}

const FRAME_VERIFICATION_BASE_INTERVAL: f64 = 1.0 / 120.0;
const FRAME_VERIFICATION_MAX_INTERVAL: f64 = 1.0;

fn frame_transition_retry_delay(attempts: u8) -> f64 {
    let exponent = i32::from(attempts.saturating_sub(1).min(10));
    (FRAME_VERIFICATION_BASE_INTERVAL * f64::powi(2.0, exponent))
        .min(FRAME_VERIFICATION_MAX_INTERVAL)
}

fn next_frame_verification_delay(transitions: &HashMap<WindowKey, FrameTransition>) -> Option<f64> {
    transitions
        .values()
        .map(|transition| frame_transition_retry_delay(transition.attempts))
        .min_by(f64::total_cmp)
}

fn should_restore_space_focus(signature_changed: bool, space_change_pending: bool) -> bool {
    signature_changed && space_change_pending
}

fn resolve_refresh_focus<T>(
    authoritative_observed: Option<T>,
    inferred_observed: Option<T>,
    recalled: Option<T>,
    previous: Option<T>,
    cold_start: Option<T>,
) -> (Option<T>, bool) {
    if let Some(observed) = authoritative_observed {
        return (Some(observed), true);
    }
    (
        inferred_observed.or(recalled).or(previous).or(cold_start),
        false,
    )
}

fn should_handoff_tabbed_split_slot(
    source: &WindowKey,
    target: &WindowKey,
    source_frame: Frame,
    target_frame: Frame,
    space_change_pending: bool,
    matching_split_slots: usize,
) -> bool {
    !space_change_pending
        && matching_split_slots == 1
        && source.pid == target.pid
        && source.bundle_id == target.bundle_id
        && source.window_id != target.window_id
        && frame_delta(source_frame, target_frame) < 24.0
}

fn window_key_metadata_matches(left: &WindowKey, right: &WindowKey) -> bool {
    left.pid == right.pid
        && left.bundle_id == right.bundle_id
        && left.window_id == right.window_id
        && left.title == right.title
}

fn window_set_signature(windows: &[ManagedWindow]) -> Vec<WindowKey> {
    let mut signature: Vec<WindowKey> = windows.iter().map(ManagedWindow::key).collect();
    sort_window_signature(&mut signature);
    signature
}

fn sort_window_signature(signature: &mut [WindowKey]) {
    signature.sort_by(|left, right| {
        left.pid
            .cmp(&right.pid)
            .then_with(|| left.window_id.cmp(&right.window_id))
            .then_with(|| left.bundle_id.cmp(&right.bundle_id))
            .then_with(|| left.title.cmp(&right.title))
    });
}

fn split_roots_for_transition(
    previous_signature: &[WindowKey],
    current_signature: &[WindowKey],
    current_roots: &[Vec<SplitNode>],
    history: &[SpaceSplitState],
    explicit_space_change: bool,
    screen_count: usize,
) -> Option<Vec<Vec<SplitNode>>> {
    if previous_signature == current_signature || !explicit_space_change {
        return None;
    }

    if let Some(state) = history
        .iter()
        .rev()
        .find(|state| state.signature == current_signature)
    {
        return Some(state.roots.clone());
    }

    Some(vec![Vec::new(); screen_count.max(current_roots.len())])
}

fn split_forest_has_completely_missing_root(
    roots: &[SplitNode],
    visible_keys: &HashSet<WindowKey>,
) -> bool {
    roots.iter().any(|root| {
        split_tree_leaf_keys(root)
            .iter()
            .all(|key| !visible_keys.contains(key))
    })
}

fn remove_key_from_split_forests(forests: &mut [Vec<SplitNode>], key: &WindowKey) -> bool {
    let mut changed = false;
    for forest in forests {
        let roots = std::mem::take(forest);
        *forest = roots
            .into_iter()
            .filter_map(|root| {
                let mut valid_keys = split_tree_keys(&root);
                if !valid_keys.remove(key) {
                    return Some(root);
                }
                changed = true;
                prune_split_root(root, &valid_keys)
            })
            .collect();
    }
    changed
}

#[cfg(test)]
fn has_meaningful_split_roots(roots: &[Vec<SplitNode>]) -> bool {
    roots
        .iter()
        .flatten()
        .any(|root| split_tree_leaf_keys(root).len() >= 2)
}

fn overlay_refresh_action(
    paused: bool,
    space_transition: bool,
    fullscreen_latched: bool,
    focused_fullscreen: bool,
) -> OverlayRefreshAction {
    if paused {
        OverlayRefreshAction::Hide
    } else if space_transition || fullscreen_latched || focused_fullscreen {
        OverlayRefreshAction::PreserveDisabled
    } else {
        OverlayRefreshAction::Update
    }
}

fn should_finish_fullscreen_space_change(
    generation: u64,
    current_generation: u64,
    space_change_pending: bool,
    fullscreen_latched: bool,
    focused_fullscreen: Option<bool>,
    fullscreen_origin: Option<&WindowKey>,
    focused: Option<&WindowKey>,
    focused_is_managed: bool,
) -> bool {
    generation == current_generation
        && space_change_pending
        && fullscreen_latched
        && focused_fullscreen == Some(false)
        && focused_is_managed
        && fullscreen_origin
            .zip(focused)
            .is_some_and(|(origin, focused)| origin != focused)
}

fn same_optional_frames(left: &[Option<Frame>], right: &[Option<Frame>]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| match (left, right) {
                (None, None) => true,
                (Some(left), Some(right)) => !frame_needs_update(*left, *right),
                _ => false,
            })
}

fn sync_persisted_order(persisted: &mut Vec<PersistentWindowKey>, active: &[WindowKey]) {
    for key in active {
        if !persisted.iter().any(|slot| slot.matches_runtime(key)) {
            persisted.push(key.persistent());
        }
    }

    let active_positions: Vec<usize> = persisted
        .iter()
        .enumerate()
        .filter(|(_, slot)| active.iter().any(|key| slot.matches_runtime(key)))
        .map(|(index, _)| index)
        .collect();
    for (position, key) in active_positions.into_iter().zip(active) {
        persisted[position] = key.persistent();
    }
}

#[cfg(test)]
mod manager_state_tests {
    use super::*;

    fn key(id: u32) -> WindowKey {
        WindowKey {
            pid: 1,
            bundle_id: Some("test.app".to_string()),
            window_id: Some(id),
            title: format!("Window {id}"),
        }
    }

    #[test]
    fn tabbed_window_handoff_uses_native_identity_not_title() {
        let source = key(1);
        let mut target = key(2);
        target.title = "Completely different project title".to_string();
        let frame = Frame {
            x: 720.0,
            y: 44.0,
            width: 720.0,
            height: 856.0,
        };

        assert!(should_handoff_tabbed_split_slot(
            &source, &target, frame, frame, false, 1
        ));
        assert!(!should_handoff_tabbed_split_slot(
            &source, &target, frame, frame, true, 1
        ));
        assert!(!should_handoff_tabbed_split_slot(
            &source, &target, frame, frame, false, 2
        ));
    }

    #[test]
    fn direct_window_drag_refreshes_immediately_after_release() {
        let mut drag = ExternalWindowDrag::default();

        assert!(drag.begin());
        drag.observe_geometry();
        assert_eq!(drag.end(), Some(true));
        assert!(!drag.enforcement_suspended());
    }

    #[test]
    fn mission_control_drag_waits_for_native_settlement_after_release() {
        let mut drag = ExternalWindowDrag::default();

        assert!(drag.begin());
        assert_eq!(drag.end(), Some(false));
        assert!(drag.enforcement_suspended());
        assert!(drag.finish_settlement());
        assert!(!drag.enforcement_suspended());
        assert_eq!(drag.end(), None);
    }

    #[test]
    fn stalled_automated_frame_target_is_retained_until_a_new_enforcement_pass() {
        let target = Frame {
            x: 0.0,
            y: 44.0,
            width: 1440.0,
            height: 856.0,
        };
        let stalled = FrameTransition {
            target,
            attempts: 4,
        };

        assert_eq!(
            next_frame_transition_attempt(Some(stalled), target, 4, false),
            None
        );
        assert_eq!(
            next_frame_transition_attempt(Some(stalled), target, 4, true),
            Some(1)
        );
    }

    #[test]
    fn frame_enforcement_retries_back_off_and_span_slow_app_launches() {
        // Early retries stay immediate so responsive apps settle within a frame or two.
        assert_eq!(
            frame_transition_retry_delay(0),
            FRAME_VERIFICATION_BASE_INTERVAL
        );
        assert_eq!(
            frame_transition_retry_delay(1),
            FRAME_VERIFICATION_BASE_INTERVAL
        );
        assert_eq!(
            frame_transition_retry_delay(2),
            FRAME_VERIFICATION_BASE_INTERVAL * 2.0
        );
        // Later retries are sparse and capped so a refusing app is never fought at 120Hz.
        assert_eq!(
            frame_transition_retry_delay(u8::MAX),
            FRAME_VERIFICATION_MAX_INTERVAL
        );
        // The full retry budget covers apps that only accept frames a couple of
        // seconds after their first window appears.
        let total: f64 = (1..=10).map(frame_transition_retry_delay).sum();
        assert!(total > 2.0, "retry budget spans {total:.2}s");

        // The shared verification timer follows the transition that needs attention soonest.
        let target = Frame {
            x: 0.0,
            y: 44.0,
            width: 1440.0,
            height: 856.0,
        };
        let mut transitions = HashMap::new();
        assert_eq!(next_frame_verification_delay(&transitions), None);
        transitions.insert(
            key(1),
            FrameTransition {
                target,
                attempts: 9,
            },
        );
        transitions.insert(
            key(2),
            FrameTransition {
                target,
                attempts: 1,
            },
        );
        assert_eq!(
            next_frame_verification_delay(&transitions),
            Some(FRAME_VERIFICATION_BASE_INTERVAL)
        );
    }

    #[test]
    fn automated_frame_transition_completes_only_at_the_observed_target() {
        let transition = FrameTransition {
            target: Frame {
                x: 720.0,
                y: 44.0,
                width: 720.0,
                height: 856.0,
            },
            attempts: 1,
        };

        assert!(!frame_transition_reached_target(
            Frame {
                x: 0.0,
                y: 22.0,
                width: 1440.0,
                height: 878.0,
            },
            transition,
        ));
        assert!(!frame_transition_reached_target(
            Frame {
                x: 720.0,
                y: 44.0,
                width: 1440.0,
                height: 878.0,
            },
            transition,
        ));
        assert!(frame_transition_reached_target(
            transition.target,
            transition
        ));
    }

    #[test]
    fn transient_window_churn_never_triggers_space_focus_restoration() {
        assert!(!should_restore_space_focus(true, false));
        assert!(!should_restore_space_focus(false, false));
        assert!(should_restore_space_focus(true, true));
    }

    #[test]
    fn observed_split_focus_wins_over_stale_space_history() {
        let (focused, authoritative) = resolve_refresh_focus(
            Some("new split window"),
            None,
            Some("previous split window"),
            Some("previous split window"),
            None,
        );

        assert_eq!(focused, Some("new split window"));
        assert!(authoritative);
    }

    #[test]
    fn missing_ax_focus_uses_history_only_for_internal_layout_selection() {
        let (focused, authoritative) = resolve_refresh_focus(
            None,
            None,
            Some("remembered window"),
            Some("old window"),
            None,
        );

        assert_eq!(focused, Some("remembered window"));
        assert!(!authoritative);
    }

    #[test]
    fn pid_only_focus_inference_never_owns_native_focus() {
        let (focused, authoritative) = resolve_refresh_focus(
            None,
            Some("only window from frontmost pid"),
            Some("remembered window"),
            None,
            None,
        );

        assert_eq!(focused, Some("only window from frontmost pid"));
        assert!(!authoritative);
    }

    #[test]
    fn unconfirmed_cmd_tab_focus_updates_selection_without_owning_native_focus() {
        let (focused, authoritative) = resolve_refresh_focus(
            None,
            Some("frontmost app window"),
            None,
            Some("previous app window"),
            None,
        );

        assert_eq!(focused, Some("frontmost app window"));
        assert!(!authoritative);
    }

    #[test]
    fn inactive_tab_keeps_its_slot_when_active_tabs_are_reordered() {
        let mut persisted = vec![key(1), key(2), key(3)]
            .into_iter()
            .map(|key| key.persistent())
            .collect();

        sync_persisted_order(&mut persisted, &[key(3), key(1)]);

        assert_eq!(
            persisted,
            vec![
                key(3).persistent(),
                key(2).persistent(),
                key(1).persistent()
            ]
        );
    }

    #[test]
    fn returning_to_a_space_restores_its_split_tree_before_reconciliation() {
        let space_a = vec![key(1), key(2), key(3)];
        let space_b = vec![key(4)];
        let nested = SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(3))],
            weights: vec![1.0, 1.0],
        };
        let split_a = SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), nested],
            weights: vec![1.0, 1.0],
        };
        let history = vec![SpaceSplitState {
            signature: space_a.clone(),
            roots: vec![vec![split_a]],
        }];

        let roots_on_b =
            split_roots_for_transition(&space_a, &space_b, &history[0].roots, &history, true, 1)
                .unwrap();
        assert!(roots_on_b[0].is_empty());

        let restored =
            split_roots_for_transition(&space_b, &space_a, &roots_on_b, &history, true, 1).unwrap();
        let restored = restored[0].first().expect("split should be restored");
        assert_eq!(split_tree_leaf_keys(restored), vec![key(1), key(2), key(3)]);
        let SplitNode::Split {
            orientation,
            children,
            ..
        } = restored
        else {
            panic!("outer split should be preserved");
        };
        assert_eq!(*orientation, SplitOrientation::Vertical);
        assert!(matches!(
            children[1],
            SplitNode::Split {
                orientation: SplitOrientation::Horizontal,
                ..
            }
        ));
    }

    #[test]
    fn ordinary_window_changes_keep_the_current_space_split_tree() {
        let previous = vec![key(1), key(2)];
        let current = vec![key(1), key(2), key(3)];
        let roots = vec![vec![SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 1.0],
        }]];

        assert!(split_roots_for_transition(&previous, &current, &roots, &[], false, 1).is_none());
    }

    #[test]
    fn ordinary_wholesale_discovery_churn_never_clears_split_trees() {
        let previous = vec![key(1), key(2)];
        let current = vec![key(3), key(4)];
        let roots = vec![vec![SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 1.0],
        }]];

        assert!(split_roots_for_transition(&previous, &current, &roots, &[], false, 1).is_none());
    }

    #[test]
    fn completely_missing_split_root_preserves_the_existing_overlay() {
        let root = SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 1.0],
        };

        assert!(split_forest_has_completely_missing_root(
            std::slice::from_ref(&root),
            &HashSet::from([key(3)])
        ));
        assert!(!split_forest_has_completely_missing_root(
            std::slice::from_ref(&root),
            &HashSet::from([key(2), key(3)])
        ));
    }

    #[test]
    fn explicit_window_destruction_only_removes_its_own_split_tree() {
        let first = SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 1.0],
        };
        let second = SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(3)), SplitNode::Leaf(key(4))],
            weights: vec![1.0, 1.0],
        };
        let mut forests = vec![vec![first, second]];

        assert!(remove_key_from_split_forests(&mut forests, &key(2)));
        assert_eq!(forests[0].len(), 1);
        assert_eq!(split_tree_leaf_keys(&forests[0][0]), vec![key(3), key(4)]);
    }

    #[test]
    fn same_space_overlap_does_not_restore_an_older_exact_snapshot() {
        let previous = vec![key(1), key(2), key(3)];
        let current = vec![key(1), key(2)];
        let live_roots = vec![vec![SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(1))],
            weights: vec![1.0, 1.0],
        }]];
        let stale_history = vec![SpaceSplitState {
            signature: current.clone(),
            roots: vec![vec![SplitNode::Split {
                orientation: SplitOrientation::Vertical,
                children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
                weights: vec![1.0, 1.0],
            }]],
        }];

        assert!(
            split_roots_for_transition(&previous, &current, &live_roots, &stale_history, false, 1,)
                .is_none()
        );
    }

    #[test]
    fn persisted_restore_requires_a_complete_split_not_one_matching_leaf() {
        let partial = vec![vec![SplitNode::Leaf(key(1))]];
        let complete = vec![vec![SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 1.0],
        }]];

        assert!(!has_meaningful_split_roots(&partial));
        assert!(has_meaningful_split_roots(&complete));
    }

    #[test]
    fn overlay_policy_preserves_the_panel_during_space_and_fullscreen_settle() {
        assert_eq!(
            overlay_refresh_action(false, true, false, false),
            OverlayRefreshAction::PreserveDisabled
        );
        assert_eq!(
            overlay_refresh_action(false, false, true, false),
            OverlayRefreshAction::PreserveDisabled
        );
        assert_eq!(
            overlay_refresh_action(false, false, false, true),
            OverlayRefreshAction::PreserveDisabled
        );
        assert_eq!(
            overlay_refresh_action(false, false, false, false),
            OverlayRefreshAction::Update
        );
        assert_eq!(
            overlay_refresh_action(true, true, true, true),
            OverlayRefreshAction::Hide
        );
    }

    #[test]
    fn managed_destination_can_finish_fullscreen_space_change_early() {
        let fullscreen = key(1);
        let mut managed = key(2);
        managed.pid = 2;

        assert!(should_finish_fullscreen_space_change(
            7,
            7,
            true,
            true,
            Some(false),
            Some(&fullscreen),
            Some(&managed),
            true,
        ));
    }

    #[test]
    fn same_app_different_window_can_finish_fullscreen_space_change_early() {
        let fullscreen = key(1);
        let managed = key(2);

        assert_eq!(fullscreen.pid, managed.pid);
        assert!(should_finish_fullscreen_space_change(
            7,
            7,
            true,
            true,
            Some(false),
            Some(&fullscreen),
            Some(&managed),
            true,
        ));
    }

    #[test]
    fn early_finish_waits_until_destination_is_ready() {
        let fullscreen = key(1);
        let managed = key(2);
        let ready = |generation, pending, latched, fullscreen_state, focused, managed| {
            should_finish_fullscreen_space_change(
                generation,
                7,
                pending,
                latched,
                fullscreen_state,
                Some(&fullscreen),
                focused,
                managed,
            )
        };

        assert!(!ready(6, true, true, Some(false), Some(&managed), true));
        assert!(!ready(7, false, true, Some(false), Some(&managed), true));
        assert!(!ready(7, true, false, Some(false), Some(&managed), true));
        assert!(!ready(7, true, true, Some(true), Some(&managed), true));
        assert!(!ready(7, true, true, None, Some(&managed), true));
        assert!(!ready(7, true, true, Some(false), Some(&fullscreen), true));
        assert!(!ready(7, true, true, Some(false), Some(&managed), false));
        assert!(!ready(7, true, true, Some(false), None, true));
    }
}
