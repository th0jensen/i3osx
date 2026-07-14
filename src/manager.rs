use crate::config::*;
use crate::events::ax_observer_callback;
use crate::layout::*;
use crate::model::*;
use crate::native::*;
use crate::overlay::TabOverlay;
use crate::screensaver::ScreensaverController;
use core_foundation::base::{CFRelease, CFTypeRef};
use libc::pid_t;
use std::collections::HashSet;
use std::process::Command;
use std::ptr;

#[derive(Clone)]
pub(crate) struct SpaceSplitState {
    signature: Vec<WindowKey>,
    roots: Vec<Option<SplitNode>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OverlayRefreshAction {
    Hide,
    PreserveDisabled,
    Update,
}

pub(crate) struct WindowManager {
    pub(crate) overlays: Vec<TabOverlay>,
    pub(crate) windows: Vec<ManagedWindow>,
    pub(crate) focused: Option<ManagedWindow>,
    pub(crate) config: AppConfig,
    pub(crate) bottom_padding: f64,
    pub(crate) floating_windows: HashSet<PersistentWindowKey>,
    pub(crate) tab_order: Vec<WindowKey>,
    pub(crate) persisted_tab_order: Vec<PersistentWindowKey>,
    pub(crate) split_roots: Vec<Option<SplitNode>>,
    pub(crate) persisted_split_roots: Vec<Option<PersistentSplitNode>>,
    pub(crate) chrome_identities: Vec<ChromeIdentity>,
    pub(crate) pending_split: Option<PendingSplit>,
    pub(crate) last_split_orientation: SplitOrientation,
    pub(crate) observed_pids: HashSet<pid_t>,
    pub(crate) observed_window_keys: HashSet<WindowKey>,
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
    pub(crate) screensaver: ScreensaverController,
}

impl WindowManager {
    pub(crate) unsafe fn new(bottom_padding: f64) -> Self {
        let config = load_config();
        let state = load_state();
        let screensaver = ScreensaverController::new(
            config.general.screensaver_timeout,
            config.general.screensaver_command.clone(),
        );
        Self {
            overlays: Vec::new(),
            windows: Vec::new(),
            focused: None,
            config,
            bottom_padding,
            floating_windows: state.floating.into_iter().collect(),
            tab_order: Vec::new(),
            persisted_tab_order: state.tab_order,
            split_roots: Vec::new(),
            persisted_split_roots: state.split_roots,
            chrome_identities: Vec::new(),
            pending_split: None,
            last_split_orientation: SplitOrientation::Vertical,
            observed_pids: HashSet::new(),
            observed_window_keys: HashSet::new(),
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
            screensaver,
        }
    }

    pub(crate) unsafe fn refresh(&mut self) {
        let _pool = AutoreleasePoolGuard::new();
        if self.paused || self.screensaver.covers_chrome() {
            crate::spacebar::hide_panels();
            self.hide_overlays();
            return;
        }

        let previous_focus = self.focused.clone();
        let had_previous_focus = previous_focus.is_some();
        let previous_signature = window_set_signature(&self.windows);
        self.remember_space_focus(&previous_signature, previous_focus.as_ref());
        self.remember_space_splits(&previous_signature);
        let ax_focus = discover_focused_window().or_else(|| discover_frontmost_window());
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
            self.ensure_overlay_count(screens.len());
            let groups = build_screen_groups(&screens, &self.windows);
            self.sync_display_chrome_visibility(&screens, &groups);
            return;
        }
        let discovered_windows = discover_windows(&self.config, &self.floating_windows);
        if discovered_windows.len() != self.windows.len() {
            eprintln!(
                "i3osx: managed window count changed {} -> {}",
                self.windows.len(),
                discovered_windows.len()
            );
        }
        self.windows = discovered_windows;
        self.stabilize_chrome_identities();
        self.ensure_ax_observers();
        self.reconcile_tab_order();
        for (index, window) in self.windows.iter_mut().enumerate() {
            window.manager_index = index;
        }
        let screens = screen_infos();
        self.known_screens = screens.clone();
        self.update_menu_bar_frames(&screens);
        self.ensure_overlay_count(screens.len());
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
            if roots.iter().any(Option::is_some) {
                eprintln!("i3osx: restored cached split tree for current Space");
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

        let observed_focus = ax_focus.as_ref().and_then(|focused| {
            self.windows
                .iter()
                .find(|window| window.same_window(focused))
                .cloned()
                .or_else(|| {
                    let mut candidates =
                        self.windows.iter().filter(|window| window.matches(focused));
                    let candidate = candidates.next();
                    candidate.filter(|_| candidates.next().is_none()).cloned()
                })
                .or_else(|| {
                    let mut candidates = self
                        .windows
                        .iter()
                        .filter(|window| window.pid == focused.pid);
                    let candidate = candidates.next();
                    candidate.filter(|_| candidates.next().is_none()).cloned()
                })
        });
        let cold_start_focus = cold_start.then(|| self.windows.first().cloned()).flatten();
        let (focused, restore_recalled_focus) = resolve_refresh_focus(
            observed_focus,
            recalled_focus.clone(),
            previous_focus,
            cold_start_focus,
        );
        self.focused = focused;

        if restore_recalled_focus && let Some(recalled) = recalled_focus.as_ref() {
            self.focus_native_window(recalled);
        }

        if !signature_changed || recalled_focus.is_some() {
            let current_focus = self.focused.clone();
            self.remember_space_focus(&current_signature, current_focus.as_ref());
        }

        let groups = build_screen_groups(&screens, &self.windows);
        self.consume_pending_split(&screens, &groups);
        self.reconcile_split_roots();
        self.apply_layout(&screens, &groups);
        self.update_overlays(&screens, &groups);
        self.remember_chrome_identities();
        self.remember_space_splits(&current_signature);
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
        let signature = window_set_signature(&self.windows);
        let focused = self.focused.clone();
        self.remember_space_focus(&signature, focused.as_ref());
        self.remember_space_splits(&signature);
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

        let Some(focused) = discover_focused_window() else {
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

        let managed = discover_windows(&self.config, &self.floating_windows)
            .iter()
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
        for overlay in &self.overlays {
            overlay.suspend_input();
        }
    }

    pub(crate) unsafe fn hide_overlays(&self) {
        for overlay in &self.overlays {
            overlay.hide();
        }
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
        self.observed_window_keys
            .retain(|key| running_pids.contains(&key.pid));
    }

    pub(crate) unsafe fn ensure_ax_observers(&mut self) {
        let pids: HashSet<pid_t> = self.windows.iter().map(|window| window.pid).collect();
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
                for notification in [
                    "AXFocusedWindowChanged",
                    "AXMainWindowChanged",
                    "AXWindowCreated",
                    "AXApplicationHidden",
                    "AXApplicationShown",
                ] {
                    let _ = AXObserverAddNotification(
                        observer,
                        app,
                        ax_string(notification),
                        ptr::null_mut(),
                    );
                }

                let source = AXObserverGetRunLoopSource(observer);
                if !source.is_null() {
                    CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopDefaultMode);
                }

                self.ax_observers.push((pid, observer));
                self.observed_pids.insert(pid);
            }

            CFRelease(app as CFTypeRef);
        }

        let current_keys: HashSet<WindowKey> =
            self.windows.iter().map(|window| window.key()).collect();
        self.observed_window_keys
            .retain(|key| current_keys.contains(key));

        for window in &self.windows {
            let key = window.key();
            if self.observed_window_keys.contains(&key) {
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
            ] {
                registered |= AXObserverAddNotification(
                    *observer,
                    window.element,
                    ax_string(notification),
                    ptr::null_mut(),
                ) == 0;
            }
            if registered {
                self.observed_window_keys.insert(key);
            }
        }
    }

    pub(crate) fn persist_state(&mut self) {
        sync_persisted_order(&mut self.persisted_tab_order, &self.tab_order);
        let state = PersistentState {
            floating: self.floating_windows.iter().cloned().collect(),
            tab_order: self.persisted_tab_order.clone(),
            split_roots: self
                .split_roots
                .iter()
                .map(|root| root.as_ref().map(persistent_split_node))
                .collect(),
        };
        self.persisted_split_roots = state.split_roots.clone();
        save_state(&state);
    }

    pub(crate) unsafe fn reload_config(&mut self) {
        self.config = load_config();
        self.screensaver.reconfigure(
            self.config.general.screensaver_timeout,
            self.config.general.screensaver_command.clone(),
        );
        if self.screensaver.configured() {
            crate::screensaver::install_input_tap();
        }
        self.bottom_padding = crate::spacebar::reload();
        eprintln!("i3osx: reloaded config from {}", config_path().display());
    }

    pub(crate) unsafe fn dump_window_diagnostics(&self) {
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
            let split_root = self
                .split_roots
                .get(group_index)
                .and_then(|root| root.as_ref());
            let tab_sequence = focus_sequence_for_group(group, &self.windows, split_root);
            let tab_index = tab_sequence.iter().position(|&index| index == window_index);
            let split_membership = split_root.and_then(|root| {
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
        self.screensaver.shutdown();
        self.paused = true;
        crate::spacebar::hide_panels();
        self.hide_overlays();
        eprintln!("i3osx: stopped window management");
    }

    pub(crate) unsafe fn screensaver_tick(&mut self) {
        if self.paused {
            return;
        }
        let was_covering_chrome = self.screensaver.covers_chrome();
        self.screensaver.tick();
        if self.screensaver.covers_chrome() {
            crate::spacebar::hide_panels();
            self.hide_overlays();
        } else if was_covering_chrome {
            crate::spacebar::show_panels();
            self.refresh();
        }
    }

    pub(crate) unsafe fn screensaver_display_topology_changed(&mut self) {
        self.screensaver.display_topology_changed();
    }

    pub(crate) unsafe fn shutdown_screensaver(&mut self) {
        self.screensaver.shutdown();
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

        self.windows.sort_by_key(|window| {
            self.tab_order
                .iter()
                .position(|key| *key == window.key())
                .unwrap_or(usize::MAX)
        });
    }

    pub(crate) fn ensure_split_root_count(&mut self, count: usize) {
        if self.split_roots.iter().all(Option::is_none) && !self.persisted_split_roots.is_empty() {
            let restored: Vec<Option<SplitNode>> = self
                .persisted_split_roots
                .iter()
                .map(|root| {
                    root.as_ref()
                        .and_then(|root| runtime_split_node(root, &self.windows))
                        .and_then(|root| {
                            let valid_keys = split_tree_keys(&root);
                            prune_split_root(root, &valid_keys)
                        })
                })
                .collect();
            if has_meaningful_split_roots(&restored) {
                self.split_roots = restored;
            }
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

    pub(crate) unsafe fn ensure_overlay_count(&mut self, count: usize) {
        while self.overlays.len() < count {
            self.overlays.push(TabOverlay::new());
        }

        for overlay in self.overlays.iter().skip(count) {
            overlay.hide();
        }
    }

    pub(crate) unsafe fn apply_layout(&mut self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        if self.focused.is_none() {
            return;
        }

        for (screen_index, group) in groups.iter().enumerate() {
            if group.is_empty() {
                continue;
            }

            let outer = frame_with_bottom_padding(screens[screen_index].frame, self.bottom_padding);
            let root = self
                .split_roots
                .get(screen_index)
                .and_then(|root| root.as_ref());
            let root_keys = root.map(split_tree_keys).unwrap_or_default();
            let root_active = self
                .focused
                .as_ref()
                .is_some_and(|focused| root_keys.contains(&focused.key()));
            let base_content = content_frame_below_tabs(outer, 1);
            let split_content = content_frame_below_tabs(outer, 2);

            if let Some(root) = root {
                let placements = active_split_placements(root, split_content, root_active);
                for (key, frame) in &placements {
                    if let Some(window) =
                        self.windows.iter_mut().find(|window| window.key() == *key)
                    {
                        if frame_needs_update(window.frame, *frame)
                            && set_ax_frame(window.element, *frame)
                        {
                            window.frame = *frame;
                        }
                    }
                }

                if root_active {
                    raise_split_windows(&self.windows, &root_keys, self.focused.as_ref());
                } else {
                    if let Some(focused) = self.focused.as_ref() {
                        if let Some(window) = self.windows.iter_mut().find(|window| {
                            window.same_window(focused) && !root_keys.contains(&window.key())
                        }) {
                            if frame_needs_update(window.frame, base_content)
                                && set_ax_frame(window.element, base_content)
                            {
                                window.frame = base_content;
                            }
                        }
                    }
                }
            } else {
                for &window_index in group {
                    let window = &mut self.windows[window_index];
                    if frame_needs_update(window.frame, base_content)
                        && set_ax_frame(window.element, base_content)
                    {
                        window.frame = base_content;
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
        self.ensure_overlay_count(screens.len());
        let groups = build_screen_groups(&screens, &self.windows);
        self.update_overlays(&screens, &groups);
    }

    pub(crate) unsafe fn update_overlays(&self, screens: &[ScreenInfo], groups: &[Vec<usize>]) {
        for (screen_index, overlay) in self.overlays.iter().enumerate() {
            let Some(group) = groups.get(screen_index) else {
                overlay.hide();
                continue;
            };

            if group.is_empty() {
                overlay.hide_tabs();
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
                frame_with_bottom_padding(screens[screen_index].frame, self.bottom_padding),
                self.menu_bar_frames.get(screen_index).copied().flatten(),
                split_root,
                self.pending_split.as_ref(),
            );
        }
        self.sync_display_chrome_visibility(screens, groups);
    }

    unsafe fn sync_display_chrome_visibility(
        &self,
        _screens: &[ScreenInfo],
        groups: &[Vec<usize>],
    ) {
        for (screen_index, overlay) in self.overlays.iter().enumerate() {
            let has_managed_windows = groups
                .get(screen_index)
                .is_some_and(|group| !group.is_empty());
            if !has_managed_windows {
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
        self.refresh();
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

    pub(crate) unsafe fn consume_pending_split(
        &mut self,
        screens: &[ScreenInfo],
        groups: &[Vec<usize>],
    ) {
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

        let root = self.split_roots[screen_index].take();
        self.split_roots[screen_index] = Some(insert_split_delta(
            root,
            anchor_key,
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

    pub(crate) fn reconcile_split_roots(&mut self) {
        let current_keys: HashSet<WindowKey> =
            self.windows.iter().map(|window| window.key()).collect();
        let mut changed = false;
        for root in &mut self.split_roots {
            if let Some(existing) = root.take() {
                let previous_keys = split_tree_leaf_keys(&existing);
                *root = prune_split_root(existing, &current_keys);
                let current_keys = root.as_ref().map(split_tree_leaf_keys).unwrap_or_default();
                changed |= previous_keys != current_keys;
            }
        }
        if changed {
            self.persist_state();
        }
    }

    pub(crate) unsafe fn toggle_floating(&mut self) {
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

    pub(crate) fn execute_ghostty_toggle(&self) {
        let script = &self.config.general.ghostty_toggle_script;
        match Command::new(script).spawn() {
            Ok(_) => eprintln!("i3osx: executed {}", script),
            Err(error) => eprintln!("i3osx: failed to execute {}: {}", script, error),
        }
    }

    pub(crate) unsafe fn move_offset(&mut self, offset: isize) {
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

    pub(crate) unsafe fn focus_offset(&mut self, offset: isize) {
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

    pub(crate) unsafe fn focus_window(&mut self, index: usize) {
        let window = self.windows[index].clone();
        self.focus_native_window(&window);

        self.focused = Some(window);
        let screens = screen_infos();
        self.ensure_overlay_count(screens.len());
        self.ensure_split_root_count(screens.len());
        let groups = build_screen_groups(&screens, &self.windows);
        let signature = window_set_signature(&self.windows);
        let current_focus = self.focused.clone();
        self.remember_space_focus(&signature, current_focus.as_ref());
        self.apply_layout(&screens, &groups);
        self.update_overlays(&screens, &groups);
    }

    pub(crate) unsafe fn focus_native_window(&self, window: &ManagedWindow) {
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

fn should_restore_space_focus(signature_changed: bool, space_change_pending: bool) -> bool {
    signature_changed && space_change_pending
}

fn resolve_refresh_focus<T>(
    observed: Option<T>,
    recalled: Option<T>,
    previous: Option<T>,
    cold_start: Option<T>,
) -> (Option<T>, bool) {
    let restore_recalled = observed.is_none() && recalled.is_some();
    (
        observed.or(recalled).or(previous).or(cold_start),
        restore_recalled,
    )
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
    current_roots: &[Option<SplitNode>],
    history: &[SpaceSplitState],
    explicit_space_change: bool,
    screen_count: usize,
) -> Option<Vec<Option<SplitNode>>> {
    if previous_signature == current_signature {
        return None;
    }

    let shares_window = previous_signature
        .iter()
        .any(|previous| current_signature.contains(previous));
    let cold_start = previous_signature.is_empty() && history.is_empty();
    if cold_start || (!explicit_space_change && shares_window) {
        return None;
    }

    if let Some(state) = history
        .iter()
        .rev()
        .find(|state| state.signature == current_signature)
    {
        return Some(state.roots.clone());
    }

    Some(vec![None; screen_count.max(current_roots.len())])
}

fn has_meaningful_split_roots(roots: &[Option<SplitNode>]) -> bool {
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
    fn transient_window_churn_never_triggers_space_focus_restoration() {
        assert!(!should_restore_space_focus(true, false));
        assert!(!should_restore_space_focus(false, false));
        assert!(should_restore_space_focus(true, true));
    }

    #[test]
    fn observed_split_focus_wins_over_stale_space_history() {
        let (focused, restore_recalled) = resolve_refresh_focus(
            Some("new split window"),
            Some("previous split window"),
            Some("previous split window"),
            None,
        );

        assert_eq!(focused, Some("new split window"));
        assert!(!restore_recalled);
    }

    #[test]
    fn space_focus_is_restored_only_without_an_observed_managed_window() {
        let (focused, restore_recalled) =
            resolve_refresh_focus(None, Some("remembered window"), Some("old window"), None);

        assert_eq!(focused, Some("remembered window"));
        assert!(restore_recalled);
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
        };
        let split_a = SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), nested],
        };
        let history = vec![SpaceSplitState {
            signature: space_a.clone(),
            roots: vec![Some(split_a)],
        }];

        let roots_on_b =
            split_roots_for_transition(&space_a, &space_b, &history[0].roots, &history, true, 1)
                .unwrap();
        assert!(roots_on_b[0].is_none());

        let restored =
            split_roots_for_transition(&space_b, &space_a, &roots_on_b, &history, true, 1).unwrap();
        let restored = restored[0].as_ref().expect("split should be restored");
        assert_eq!(split_tree_leaf_keys(restored), vec![key(1), key(2), key(3)]);
        let SplitNode::Split {
            orientation,
            children,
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
        let roots = vec![Some(SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        })];

        assert!(split_roots_for_transition(&previous, &current, &roots, &[], false, 1).is_none());
    }

    #[test]
    fn same_space_overlap_does_not_restore_an_older_exact_snapshot() {
        let previous = vec![key(1), key(2), key(3)];
        let current = vec![key(1), key(2)];
        let live_roots = vec![Some(SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            children: vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(1))],
        })];
        let stale_history = vec![SpaceSplitState {
            signature: current.clone(),
            roots: vec![Some(SplitNode::Split {
                orientation: SplitOrientation::Vertical,
                children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            })],
        }];

        assert!(
            split_roots_for_transition(&previous, &current, &live_roots, &stale_history, false, 1,)
                .is_none()
        );
    }

    #[test]
    fn persisted_restore_requires_a_complete_split_not_one_matching_leaf() {
        let partial = vec![Some(SplitNode::Leaf(key(1)))];
        let complete = vec![Some(SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        })];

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
