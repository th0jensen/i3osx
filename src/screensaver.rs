use crate::events::with_manager;
use crate::model::ScreenInfo;
use crate::native::*;
use block::ConcreteBlock;
use cocoa::base::{NO, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect};
use core_foundation::base::{CFRelease, CFTypeRef};
use libc::{SIGKILL, SIGTERM, c_void, kill, pid_t};
use objc::{class, msg_send, sel, sel_impl};
use std::cell::Cell;
use std::collections::HashSet;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::time::{Duration, Instant};

const GHOSTTY_EXECUTABLE: &str = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
const SESSION_TITLE_PREFIX: &str = "i3osx-screensaver:";
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(8);
const DISMISS_DISCOVERY_GRACE: Duration = Duration::from_millis(250);
const TERMINATION_GRACE: Duration = Duration::from_secs(2);
const CURSOR_HIDE_DELAY: Duration = Duration::from_secs(2);
const SCREENSAVER_WINDOW_LEVEL_KEY: i32 = 13;

static EVENT_TAP_AVAILABLE: AtomicBool = AtomicBool::new(false);
static TERMINATION_REQUESTED: AtomicBool = AtomicBool::new(false);
static SCREENSAVER_GHOSTTY_PID: AtomicI32 = AtomicI32::new(0);
static INPUT_LIFECYCLE: AtomicU8 = AtomicU8::new(ScreensaverLifecycle::Inactive as u8);
static INPUT_SIGNALS: InputSignals = InputSignals::new();

thread_local! {
    static EVENT_TAP: Cell<CFMachPortRef> = const { Cell::new(ptr::null_mut()) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum ScreensaverLifecycle {
    Inactive,
    Activating,
    Active,
    Dismissing,
}

impl ScreensaverLifecycle {
    fn from_atomic(value: u8) -> Self {
        match value {
            value if value == Self::Activating as u8 => Self::Activating,
            value if value == Self::Active as u8 => Self::Active,
            value if value == Self::Dismissing as u8 => Self::Dismissing,
            _ => Self::Inactive,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UserInput {
    Keyboard,
    Mouse,
    MouseMotion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InputDecision {
    ResetTimer,
    PassThrough,
    DismissAndConsume,
    Consume,
}

struct InputSignals {
    activity_pending: AtomicBool,
    dismissal_requested: AtomicBool,
    cursor_motion_pending: AtomicBool,
}

impl InputSignals {
    const fn new() -> Self {
        Self {
            activity_pending: AtomicBool::new(false),
            dismissal_requested: AtomicBool::new(false),
            cursor_motion_pending: AtomicBool::new(false),
        }
    }

    fn record(&self, state: ScreensaverLifecycle, input: UserInput) -> bool {
        if input == UserInput::MouseMotion
            && matches!(
                state,
                ScreensaverLifecycle::Activating | ScreensaverLifecycle::Active
            )
        {
            self.cursor_motion_pending.store(true, Ordering::Release);
        }
        match input_decision(state, input) {
            InputDecision::ResetTimer => {
                self.activity_pending.store(true, Ordering::Release);
                false
            }
            InputDecision::PassThrough => false,
            InputDecision::DismissAndConsume => {
                self.dismissal_requested.store(true, Ordering::Release);
                true
            }
            InputDecision::Consume => true,
        }
    }

    fn take_activity(&self) -> bool {
        self.activity_pending.swap(false, Ordering::AcqRel)
    }

    fn take_dismissal(&self) -> bool {
        self.dismissal_requested.swap(false, Ordering::AcqRel)
    }

    fn take_cursor_motion(&self) -> bool {
        self.cursor_motion_pending.swap(false, Ordering::AcqRel)
    }

    fn clear(&self) {
        self.activity_pending.store(false, Ordering::Release);
        self.dismissal_requested.store(false, Ordering::Release);
        self.cursor_motion_pending.store(false, Ordering::Release);
    }
}

fn input_decision(state: ScreensaverLifecycle, input: UserInput) -> InputDecision {
    match (state, input) {
        (ScreensaverLifecycle::Inactive, _) => InputDecision::ResetTimer,
        (ScreensaverLifecycle::Activating | ScreensaverLifecycle::Active, UserInput::Keyboard) => {
            InputDecision::DismissAndConsume
        }
        (ScreensaverLifecycle::Dismissing, UserInput::Keyboard) => InputDecision::Consume,
        (_, UserInput::Mouse | UserInput::MouseMotion) => InputDecision::PassThrough,
    }
}

pub(crate) fn record_user_input(input: UserInput) -> bool {
    let state = ScreensaverLifecycle::from_atomic(INPUT_LIFECYCLE.load(Ordering::Acquire));
    INPUT_SIGNALS.record(state, input)
}

fn should_cleanup_for_process_exit(state: ScreensaverLifecycle, process_alive: bool) -> bool {
    state == ScreensaverLifecycle::Active && !process_alive
}

fn needs_black_cover(
    display_is_primary: bool,
    remove_primary_cover: bool,
    primary_changed: bool,
) -> bool {
    !display_is_primary || !remove_primary_cover || primary_changed
}

fn should_escalate_dismissal(elapsed: Duration, process_alive: bool) -> bool {
    process_alive && elapsed >= TERMINATION_GRACE
}

fn should_hide_cursor(cursor_hidden: bool, idle: Duration) -> bool {
    !cursor_hidden && idle >= CURSOR_HIDE_DELAY
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CursorUpdateAction {
    None,
    Hide,
    ReassertHidden,
}

fn cursor_update_action(cursor_hidden: bool, idle: Duration) -> CursorUpdateAction {
    if cursor_hidden {
        CursorUpdateAction::ReassertHidden
    } else if should_hide_cursor(false, idle) {
        CursorUpdateAction::Hide
    } else {
        CursorUpdateAction::None
    }
}

fn dismissal_is_complete(
    elapsed: Duration,
    process_alive: bool,
    process_handle_alive: bool,
) -> bool {
    elapsed >= DISMISS_DISCOVERY_GRACE && !process_alive && !process_handle_alive
}

fn should_activate(
    state: ScreensaverLifecycle,
    timeout: Duration,
    idle: Duration,
    configured: bool,
    input_tap_available: bool,
) -> bool {
    state == ScreensaverLifecycle::Inactive
        && configured
        && input_tap_available
        && !timeout.is_zero()
        && idle >= timeout
}

fn desired_display_roles(screens: &[ScreenInfo]) -> Vec<(u32, bool)> {
    let primary = screens
        .iter()
        .find(|screen| screen.is_primary)
        .or_else(|| screens.first())
        .map(|screen| screen.display_id);
    screens
        .iter()
        .map(|screen| (screen.display_id, Some(screen.display_id) == primary))
        .collect()
}

fn quote_shell_word(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn ghostty_launch_arguments(title: &str, command: &str) -> Vec<String> {
    vec![
        "--config-default-files=false".into(),
        "--window-save-state=never".into(),
        format!("--title={title}"),
        "--window-decoration=none".into(),
        "--theme=Gruber Darker".into(),
        "--confirm-close-surface=false".into(),
        "--shell-integration=none".into(),
        format!("--command=/bin/sh -lc {}", quote_shell_word(command)),
    ]
}

struct DarkDisplayOverlay {
    display_id: u32,
    panel: id,
    content: id,
}

impl DarkDisplayOverlay {
    unsafe fn new(screen: ScreenInfo) -> Option<Self> {
        let frame = ns_rect_from_ax_frame(screen.physical_frame);
        let panel: id = msg_send![class!(NSPanel), alloc];
        if panel == nil {
            return None;
        }
        let panel: id = msg_send![panel, initWithContentRect: frame styleMask: NS_WINDOW_STYLE_MASK_BORDERLESS | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL backing: NS_BACKING_STORE_BUFFERED defer: NO];
        if panel == nil {
            return None;
        }
        let black: id = msg_send![class!(NSColor), blackColor];
        let _: () = msg_send![panel, setOpaque: YES];
        let _: () = msg_send![panel, setHasShadow: NO];
        let _: () = msg_send![panel, setBackgroundColor: black];
        let _: () = msg_send![panel, setIgnoresMouseEvents: NO];
        let _: () = msg_send![panel, setHidesOnDeactivate: NO];
        let _: () = msg_send![panel, setReleasedWhenClosed: NO];
        let _: () = msg_send![panel, setCanHide: NO];
        let _: () = msg_send![panel, setLevel: CGWindowLevelForKey(SCREENSAVER_WINDOW_LEVEL_KEY)];
        let _: () =
            msg_send![panel, setCollectionBehavior: screensaver_panel_collection_behavior()];

        let content: id = msg_send![class!(NSView), alloc];
        let content: id =
            msg_send![content, initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), frame.size)];
        if content == nil {
            let _: () = msg_send![panel, release];
            return None;
        }
        let _: () = msg_send![content, setWantsLayer: YES];
        let layer: id = msg_send![content, layer];
        let black_cg: id = msg_send![black, CGColor];
        let _: () = msg_send![layer, setBackgroundColor: black_cg];
        let _: () = msg_send![panel, setContentView: content];
        let _: () = msg_send![panel, orderFrontRegardless];
        Some(Self {
            display_id: screen.display_id,
            panel,
            content,
        })
    }

    unsafe fn update(&self, screen: ScreenInfo) {
        let frame = ns_rect_from_ax_frame(screen.physical_frame);
        let _: () = msg_send![self.panel, setFrame: frame display: YES];
        let _: () =
            msg_send![self.content, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), frame.size)];
        let _: () = msg_send![self.panel, orderFrontRegardless];
    }
}

impl Drop for DarkDisplayOverlay {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.panel, orderOut: nil];
            let _: () = msg_send![self.content, release];
            let _: () = msg_send![self.panel, release];
        }
    }
}

struct ScreensaverSession {
    id: String,
    title: String,
    ghostty_process: Option<Child>,
    ghostty_pid: Option<pid_t>,
    ghostty_window_id: Option<u32>,
    primary_display_id: Option<u32>,
    overlays: Vec<DarkDisplayOverlay>,
    hidden_cursor_displays: HashSet<u32>,
    cursor_hidden: bool,
    cursor_last_moved_at: Instant,
    previous_frontmost_pid: Option<pid_t>,
    started_at: Instant,
    dismiss_started_at: Option<Instant>,
    termination_targets: HashSet<pid_t>,
    kill_escalated: bool,
}

impl ScreensaverSession {
    unsafe fn new(generation: u64, command: &str) -> Result<Self, String> {
        let screens = screen_infos();
        if screens.is_empty() {
            return Err("no displays are available".into());
        }
        let mut overlays = Vec::new();
        for screen in screens.iter().copied() {
            if screen.is_primary {
                // Do not black out the primary display. The Ghostty screensaver
                // instance itself will cover it. (User request: stop blacking out the screen.)
                continue;
            }
            let overlay = DarkDisplayOverlay::new(screen)
                .ok_or_else(|| format!("failed to darken display {}", screen.display_id))?;
            overlays.push(overlay);
        }

        let previous_frontmost_pid = frontmost_application_pid();
        let id = format!("{}-{generation}", std::process::id());
        let title = format!("{SESSION_TITLE_PREFIX}{id}");
        let arguments = ghostty_launch_arguments(&title, command);
        let ghostty_process = Command::new(GHOSTTY_EXECUTABLE)
            .args(&arguments)
            .env("I3OSX_SCREENSAVER_ID", &id)
            .process_group(0)
            .spawn()
            .map_err(|error| format!("failed to launch Ghostty: {error}"))?;
        let ghostty_pid = ghostty_process.id() as pid_t;
        SCREENSAVER_GHOSTTY_PID.store(ghostty_pid, Ordering::Release);

        Ok(Self {
            id,
            title,
            ghostty_process: Some(ghostty_process),
            ghostty_pid: Some(ghostty_pid),
            ghostty_window_id: None,
            primary_display_id: None,
            overlays,
            hidden_cursor_displays: HashSet::new(),
            cursor_hidden: false,
            cursor_last_moved_at: Instant::now(),
            previous_frontmost_pid,
            started_at: Instant::now(),
            dismiss_started_at: None,
            termination_targets: HashSet::new(),
            kill_escalated: false,
        })
    }

    fn process_exited(&mut self) -> bool {
        self.ghostty_process
            .as_mut()
            .is_some_and(|process| process.try_wait().ok().flatten().is_some())
    }

    unsafe fn configure_primary_window(&mut self, screens: &[ScreenInfo]) -> Result<bool, String> {
        let Some(primary) = screens
            .iter()
            .find(|screen| screen.is_primary)
            .or_else(|| screens.first())
            .copied()
        else {
            return Err("primary display disappeared".into());
        };
        let Some(pid) = self.ghostty_pid else {
            return Ok(false);
        };
        // Prefer exact title match (the one we forced at launch). Fall back to first window
        // of this dedicated Ghostty pid (new -n instance should only have the screensaver surface).
        let window =
            ax_window_with_title(pid, &self.title).or_else(|| ax_first_window_for_pid(pid));
        let Some(window) = window else {
            return Ok(false);
        };
        let frame_ready = ax_frame(window)
            .is_some_and(|frame| !frame_needs_update(frame, primary.physical_frame))
            || set_ax_frame(window, primary.physical_frame);
        if !frame_ready {
            CFRelease(window as CFTypeRef);
            return Ok(false);
        }
        // Prefer private _AXUIElementGetWindow for reliable CGWindowID from the AX element
        // we already matched by title. Fall back to CG snapshot by title (may race on fresh windows).
        let window_id = ax_window_id(window).or_else(|| cg_window_id_with_title(pid, &self.title));
        CFRelease(window as CFTypeRef);
        let Some(window_id) = window_id else {
            return Ok(false);
        };
        configure_screensaver_window(window_id);
        self.ghostty_window_id = Some(window_id);
        self.primary_display_id = Some(primary.display_id);
        Ok(true)
    }

    unsafe fn reconcile_displays(&mut self, remove_primary_cover: bool) -> Result<(), String> {
        let screens = screen_infos();
        let roles = desired_display_roles(&screens);
        let new_primary = roles
            .iter()
            .find_map(|(display, primary)| primary.then_some(*display));
        let primary_changed = self.primary_display_id != new_primary;
        let connected: HashSet<u32> = roles.iter().map(|(display, _)| *display).collect();
        self.overlays
            .retain(|overlay| connected.contains(&overlay.display_id));

        for screen in screens.iter().copied() {
            let is_primary = Some(screen.display_id) == new_primary;
            if needs_black_cover(is_primary, remove_primary_cover, primary_changed) {
                if let Some(overlay) = self
                    .overlays
                    .iter()
                    .find(|overlay| overlay.display_id == screen.display_id)
                {
                    overlay.update(screen);
                } else {
                    self.overlays
                        .push(DarkDisplayOverlay::new(screen).ok_or_else(|| {
                            format!("failed to darken display {}", screen.display_id)
                        })?);
                }
            } else {
                self.overlays
                    .retain(|overlay| overlay.display_id != screen.display_id);
            }
        }

        if remove_primary_cover {
            if !self.configure_primary_window(&screens)? {
                return Err("screensaver Ghostty window disappeared".into());
            }
            if let Some(primary) = self.primary_display_id {
                self.overlays
                    .retain(|overlay| overlay.display_id != primary);
            }
        }

        let disconnected: Vec<u32> = self
            .hidden_cursor_displays
            .difference(&connected)
            .copied()
            .collect();
        for display_id in disconnected {
            let _ = CGDisplayShowCursor(display_id);
            self.hidden_cursor_displays.remove(&display_id);
        }
        if remove_primary_cover && self.cursor_hidden {
            let newly_connected: Vec<u32> = connected
                .difference(&self.hidden_cursor_displays)
                .copied()
                .collect();
            for display_id in newly_connected {
                if CGDisplayHideCursor(display_id) == 0 {
                    self.hidden_cursor_displays.insert(display_id);
                }
            }
            self.cursor_hidden = screens
                .iter()
                .all(|screen| self.hidden_cursor_displays.contains(&screen.display_id));
        }
        Ok(())
    }

    unsafe fn show_cursor_for_motion(&mut self, now: Instant) {
        for display_id in self.hidden_cursor_displays.drain() {
            let _ = CGDisplayShowCursor(display_id);
        }
        self.cursor_hidden = false;
        self.cursor_last_moved_at = now;
    }

    unsafe fn hide_cursor(&mut self) {
        let screens = screen_infos();
        for screen in &screens {
            if !self.hidden_cursor_displays.contains(&screen.display_id)
                && CGDisplayHideCursor(screen.display_id) == 0
            {
                self.hidden_cursor_displays.insert(screen.display_id);
            }
        }
        self.cursor_hidden = !screens.is_empty()
            && screens
                .iter()
                .all(|screen| self.hidden_cursor_displays.contains(&screen.display_id));
    }

    unsafe fn reassert_hidden_cursor(&mut self) {
        let screens = screen_infos();
        for screen in &screens {
            if self.hidden_cursor_displays.remove(&screen.display_id) {
                let _ = CGDisplayShowCursor(screen.display_id);
            }
            if CGDisplayHideCursor(screen.display_id) == 0 {
                self.hidden_cursor_displays.insert(screen.display_id);
            }
        }
        self.cursor_hidden = !screens.is_empty()
            && screens
                .iter()
                .all(|screen| self.hidden_cursor_displays.contains(&screen.display_id));
    }

    unsafe fn update_cursor_visibility(&mut self, now: Instant) {
        match cursor_update_action(
            self.cursor_hidden,
            now.duration_since(self.cursor_last_moved_at),
        ) {
            CursorUpdateAction::ReassertHidden => {
                // Becoming key can make AppKit show the cursor behind our back. Normalize
                // our previous hide once, then reassert exactly one balanced hide level.
                self.reassert_hidden_cursor();
            }
            CursorUpdateAction::Hide => self.hide_cursor(),
            CursorUpdateAction::None => {}
        }
    }

    fn refresh_termination_targets(&mut self) {
        if let Some(pid) = self.ghostty_pid {
            self.termination_targets.insert(pid);
        }
    }

    unsafe fn signal_termination_targets(&self, signal: i32) {
        for process_group in &self.termination_targets {
            if kill(-*process_group, 0) == 0 {
                let _ = kill(-*process_group, signal);
            }
        }
    }

    fn process_handle_alive(&mut self) -> bool {
        self.ghostty_process
            .as_mut()
            .is_some_and(|process| process.try_wait().is_ok_and(|status| status.is_none()))
    }

    unsafe fn termination_process_alive(&self) -> bool {
        self.termination_targets
            .iter()
            .any(|process_group| kill(-*process_group, 0) == 0)
    }

    unsafe fn begin_dismissal(&mut self) {
        if self.dismiss_started_at.is_some() {
            return;
        }
        self.dismiss_started_at = Some(Instant::now());
        if let Some(window_id) = self.ghostty_window_id.take() {
            order_out_screensaver_window(window_id);
        }
        self.overlays.clear();
        for display_id in self.hidden_cursor_displays.drain() {
            let _ = CGDisplayShowCursor(display_id);
        }
        self.cursor_hidden = false;
        self.refresh_termination_targets();
        self.signal_termination_targets(SIGTERM);
        if let Some(pid) = self.previous_frontmost_pid {
            activate_app(pid);
        }
    }

    unsafe fn process_alive(&self) -> bool {
        self.ghostty_pid.is_some_and(|pid| kill(-pid, 0) == 0)
    }
}

pub(crate) struct ScreensaverController {
    state: ScreensaverLifecycle,
    timeout: Duration,
    command: String,
    last_activity: Instant,
    generation: u64,
    session: Option<ScreensaverSession>,
}

impl ScreensaverController {
    pub(crate) fn new(timeout_seconds: u64, command: String) -> Self {
        INPUT_SIGNALS.clear();
        INPUT_LIFECYCLE.store(ScreensaverLifecycle::Inactive as u8, Ordering::Release);
        Self {
            state: ScreensaverLifecycle::Inactive,
            timeout: Duration::from_secs(timeout_seconds),
            command,
            last_activity: Instant::now(),
            generation: 0,
            session: None,
        }
    }

    fn set_state(&mut self, state: ScreensaverLifecycle) {
        self.state = state;
        INPUT_LIFECYCLE.store(state as u8, Ordering::Release);
    }

    pub(crate) fn configured(&self) -> bool {
        !self.timeout.is_zero() && !self.command.trim().is_empty()
    }

    pub(crate) fn covers_chrome(&self) -> bool {
        matches!(
            self.state,
            ScreensaverLifecycle::Activating | ScreensaverLifecycle::Active
        )
    }

    pub(crate) unsafe fn tick(&mut self) {
        let now = Instant::now();

        if INPUT_SIGNALS.take_cursor_motion()
            && let Some(session) = self.session.as_mut()
        {
            session.show_cursor_for_motion(now);
        }
        if INPUT_SIGNALS.take_activity() {
            self.last_activity = now;
        }
        if INPUT_SIGNALS.take_dismissal()
            && matches!(
                self.state,
                ScreensaverLifecycle::Activating | ScreensaverLifecycle::Active
            )
        {
            self.start_dismissal();
        }

        if should_activate(
            self.state,
            self.timeout,
            now.duration_since(self.last_activity),
            self.configured(),
            EVENT_TAP_AVAILABLE.load(Ordering::Acquire),
        ) {
            self.start_activation();
        }

        match self.state {
            ScreensaverLifecycle::Activating => self.tick_activating(now),
            ScreensaverLifecycle::Active => self.tick_active(now),
            ScreensaverLifecycle::Dismissing => self.tick_dismissing(now),
            ScreensaverLifecycle::Inactive => {}
        }
    }

    unsafe fn start_activation(&mut self) {
        if self.state != ScreensaverLifecycle::Inactive {
            return;
        }
        self.set_state(ScreensaverLifecycle::Activating);
        self.generation = self.generation.wrapping_add(1);
        match ScreensaverSession::new(self.generation, &self.command) {
            Ok(session) => self.session = Some(session),
            Err(error) => {
                eprintln!("i3osx: screensaver activation failed: {error}");
                self.finish_inactive();
            }
        }
    }

    unsafe fn tick_activating(&mut self, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            self.finish_inactive();
            return;
        };
        if session.process_exited() {
            eprintln!("i3osx: screensaver Ghostty exited before creating its window");
            self.start_dismissal();
            return;
        }
        match session.configure_primary_window(&screen_infos()) {
            Ok(true) => match session.reconcile_displays(true) {
                Ok(()) => {
                    session.cursor_last_moved_at =
                        now.checked_sub(CURSOR_HIDE_DELAY).unwrap_or(now);
                    session.hide_cursor();
                    let session_id = session.id.clone();
                    let ghostty_pid = session.ghostty_pid;
                    self.set_state(ScreensaverLifecycle::Active);
                    eprintln!("i3osx: screensaver active session={session_id} pid={ghostty_pid:?}");
                }
                Err(error) => {
                    eprintln!("i3osx: screensaver display setup failed: {error}");
                    self.start_dismissal();
                }
            },
            Ok(false) if now.duration_since(session.started_at) < ACTIVATION_TIMEOUT => {}
            Ok(false) => {
                eprintln!("i3osx: screensaver Ghostty launch timed out");
                self.start_dismissal();
            }
            Err(error) => {
                eprintln!("i3osx: screensaver activation failed: {error}");
                self.start_dismissal();
            }
        }
    }

    unsafe fn tick_active(&mut self, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            self.finish_inactive();
            return;
        };
        if should_cleanup_for_process_exit(self.state, session.process_alive()) {
            eprintln!("i3osx: screensaver command exited");
            self.start_dismissal();
            return;
        }
        if let Err(error) = session.reconcile_displays(true) {
            eprintln!("i3osx: screensaver session lost its window: {error}");
            self.start_dismissal();
            return;
        }
        session.update_cursor_visibility(now);
    }

    unsafe fn tick_dismissing(&mut self, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            self.finish_inactive();
            return;
        };
        session.refresh_termination_targets();
        let elapsed = session
            .dismiss_started_at
            .map_or(Duration::ZERO, |started| now.duration_since(started));
        let process_alive = session.termination_process_alive();
        if should_escalate_dismissal(elapsed, process_alive) {
            if !session.kill_escalated {
                eprintln!("i3osx: screensaver process did not exit after SIGTERM; sending SIGKILL");
                session.kill_escalated = true;
            }
            session.signal_termination_targets(SIGKILL);
        }
        let process_alive = session.termination_process_alive();
        let process_handle_alive = session.process_handle_alive();
        if dismissal_is_complete(elapsed, process_alive, process_handle_alive) {
            self.finish_inactive();
        }
    }

    unsafe fn start_dismissal(&mut self) {
        if matches!(
            self.state,
            ScreensaverLifecycle::Inactive | ScreensaverLifecycle::Dismissing
        ) {
            return;
        }
        self.set_state(ScreensaverLifecycle::Dismissing);
        if let Some(session) = self.session.as_mut() {
            session.begin_dismissal();
        } else {
            self.finish_inactive();
        }
    }

    fn finish_inactive(&mut self) {
        self.session = None;
        SCREENSAVER_GHOSTTY_PID.store(0, Ordering::Release);
        INPUT_SIGNALS.clear();
        self.set_state(ScreensaverLifecycle::Inactive);
        self.last_activity = Instant::now();
    }

    pub(crate) unsafe fn reconfigure(&mut self, timeout_seconds: u64, command: String) {
        let changed =
            self.timeout != Duration::from_secs(timeout_seconds) || self.command != command;
        if changed && self.state != ScreensaverLifecycle::Inactive {
            self.start_dismissal();
        }
        self.timeout = Duration::from_secs(timeout_seconds);
        self.command = command;
        self.last_activity = Instant::now();
    }

    pub(crate) unsafe fn display_topology_changed(&mut self) {
        if let Some(session) = self.session.as_mut()
            && matches!(
                self.state,
                ScreensaverLifecycle::Activating | ScreensaverLifecycle::Active
            )
            && let Err(error) =
                session.reconcile_displays(self.state == ScreensaverLifecycle::Active)
        {
            eprintln!("i3osx: screensaver display reconfiguration failed: {error}");
            self.start_dismissal();
        }
    }

    pub(crate) unsafe fn shutdown(&mut self) {
        if self.state != ScreensaverLifecycle::Inactive {
            self.start_dismissal();
        }
        if let Some(session) = self.session.as_mut() {
            session.begin_dismissal();
            session.refresh_termination_targets();
            session.signal_termination_targets(SIGKILL);
        }
        self.finish_inactive();
    }
}

pub(crate) fn owns_process(pid: pid_t) -> bool {
    pid > 0 && SCREENSAVER_GHOSTTY_PID.load(Ordering::Acquire) == pid
}

pub(crate) fn is_screensaver_title(title: &str) -> bool {
    title.starts_with(SESSION_TITLE_PREFIX)
}

fn is_hardware_event_source(source_pid: i64) -> bool {
    source_pid <= 0
}

fn input_event_mask() -> u64 {
    [
        K_CG_EVENT_LEFT_MOUSE_DOWN,
        K_CG_EVENT_RIGHT_MOUSE_DOWN,
        K_CG_EVENT_MOUSE_MOVED,
        K_CG_EVENT_LEFT_MOUSE_DRAGGED,
        K_CG_EVENT_RIGHT_MOUSE_DRAGGED,
        K_CG_EVENT_KEY_DOWN,
        K_CG_EVENT_KEY_UP,
        K_CG_EVENT_FLAGS_CHANGED,
        K_CG_EVENT_SYSTEM_DEFINED,
        K_CG_EVENT_SCROLL_WHEEL,
        K_CG_EVENT_OTHER_MOUSE_DOWN,
        K_CG_EVENT_OTHER_MOUSE_DRAGGED,
    ]
    .into_iter()
    .fold(0, |mask, event_type| mask | (1_u64 << event_type))
}

unsafe extern "C" fn input_event_callback(
    _: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    _: *mut c_void,
) -> CGEventRef {
    if matches!(
        event_type,
        K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT | K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    ) {
        EVENT_TAP.with(|tap| {
            if !tap.get().is_null() {
                CGEventTapEnable(tap.get(), 1);
            }
        });
        return event;
    }

    // Hardware events report no originating userspace PID. Ignore events posted by
    // i3osx or other applications so synthetic window-management activity cannot
    // reset the idle timer, reveal the cursor, or dismiss the screensaver.
    if !is_hardware_event_source(CGEventGetIntegerValueField(
        event,
        K_CG_EVENT_SOURCE_UNIX_PROCESS_ID,
    )) {
        return event;
    }

    let input = match event_type {
        // Dismiss on any keyboard keypress (down/up/flags). Treat SYSTEM_DEFINED
        // (could be from touchpad gestures, media, etc.) as mouse so it does not
        // dismiss (per user: keypress except touchpad).
        K_CG_EVENT_KEY_DOWN | K_CG_EVENT_KEY_UP | K_CG_EVENT_FLAGS_CHANGED => {
            Some(UserInput::Keyboard)
        }
        K_CG_EVENT_MOUSE_MOVED
        | K_CG_EVENT_LEFT_MOUSE_DRAGGED
        | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
        | K_CG_EVENT_OTHER_MOUSE_DRAGGED => Some(UserInput::MouseMotion),
        K_CG_EVENT_SYSTEM_DEFINED
        | K_CG_EVENT_LEFT_MOUSE_DOWN
        | K_CG_EVENT_RIGHT_MOUSE_DOWN
        | K_CG_EVENT_SCROLL_WHEEL
        | K_CG_EVENT_OTHER_MOUSE_DOWN => Some(UserInput::Mouse),
        _ => None,
    };

    let consume = input.is_some_and(record_user_input);

    // The callback only publishes atomic signals. UI, AX, focus, and process cleanup
    // run from the main-thread timer, while this first keyboard event is suppressed
    // immediately so it never reaches the screensaver command.
    if consume { ptr::null_mut() } else { event }
}

pub(crate) unsafe fn install_input_tap() {
    if EVENT_TAP_AVAILABLE.load(Ordering::Acquire) || EVENT_TAP.with(|tap| !tap.get().is_null()) {
        return;
    }
    if CGPreflightListenEventAccess() == 0 {
        let _ = CGRequestListenEventAccess();
    }
    let tap = CGEventTapCreate(
        0, // kCGHIDEventTap -- stronger, captures before session/fullscreen apps
        0,
        0,
        input_event_mask(),
        input_event_callback,
        ptr::null_mut(),
    );
    if tap.is_null() {
        EVENT_TAP_AVAILABLE.store(false, Ordering::Release);
        eprintln!(
            "i3osx: screensaver disabled because the keyboard event tap could not be created; grant Input Monitoring"
        );
        return;
    }
    let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
    if source.is_null() {
        CFMachPortInvalidate(tap);
        EVENT_TAP_AVAILABLE.store(false, Ordering::Release);
        eprintln!("i3osx: screensaver disabled because its event-tap run-loop source failed");
        return;
    }
    CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
    CFRelease(source as CFTypeRef);
    CGEventTapEnable(tap, 1);
    EVENT_TAP.with(|stored| stored.set(tap));
    EVENT_TAP_AVAILABLE.store(true, Ordering::Release);
}

unsafe extern "C" fn termination_signal_handler(_: libc::c_int) {
    TERMINATION_REQUESTED.store(true, Ordering::Release);
}

unsafe fn install_termination_signal_handlers() {
    let mut action: libc::sigaction = std::mem::zeroed();
    action.sa_sigaction = termination_signal_handler as *const () as usize;
    libc::sigemptyset(&mut action.sa_mask);
    libc::sigaction(SIGTERM, &action, ptr::null_mut());
    libc::sigaction(libc::SIGINT, &action, ptr::null_mut());
}

pub(crate) unsafe fn install_timer() {
    install_termination_signal_handlers();
    let block = ConcreteBlock::new(|_: id| {
        if TERMINATION_REQUESTED.swap(false, Ordering::AcqRel) {
            with_manager(|manager| unsafe { manager.shutdown_screensaver() });
            unsafe {
                let app: id = msg_send![class!(NSApplication), sharedApplication];
                let _: () = msg_send![app, terminate: nil];
            }
            return;
        }
        with_manager(|manager| unsafe { manager.screensaver_tick() });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Frame;

    fn screen(display_id: u32, is_primary: bool) -> ScreenInfo {
        let frame = Frame {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        ScreenInfo {
            display_id,
            is_primary,
            frame,
            physical_frame: frame,
        }
    }

    #[test]
    fn timeout_boundary_activates_once_only_from_inactive() {
        assert!(should_activate(
            ScreensaverLifecycle::Inactive,
            Duration::from_secs(300),
            Duration::from_secs(300),
            true,
            true,
        ));
        assert!(!should_activate(
            ScreensaverLifecycle::Activating,
            Duration::from_secs(300),
            Duration::from_secs(600),
            true,
            true,
        ));
        assert!(!should_activate(
            ScreensaverLifecycle::Dismissing,
            Duration::from_secs(300),
            Duration::from_secs(600),
            true,
            true,
        ));
        assert!(!should_activate(
            ScreensaverLifecycle::Inactive,
            Duration::ZERO,
            Duration::from_secs(600),
            true,
            true,
        ));
    }

    #[test]
    fn synthetic_input_is_not_treated_as_user_activity() {
        assert!(is_hardware_event_source(0));
        assert!(!is_hardware_event_source(std::process::id() as i64));
        assert!(!is_hardware_event_source(42));
    }

    #[test]
    fn only_keyboard_dismisses_and_is_consumed() {
        assert_eq!(
            input_decision(ScreensaverLifecycle::Active, UserInput::Keyboard),
            InputDecision::DismissAndConsume
        );
        assert_eq!(
            input_decision(ScreensaverLifecycle::Active, UserInput::Mouse),
            InputDecision::PassThrough
        );
        assert_eq!(
            input_decision(ScreensaverLifecycle::Inactive, UserInput::Mouse),
            InputDecision::ResetTimer
        );
        assert_eq!(
            input_decision(ScreensaverLifecycle::Dismissing, UserInput::Keyboard),
            InputDecision::Consume
        );
    }

    #[test]
    fn event_tap_signals_activity_and_keyboard_dismissal_without_running_cleanup() {
        let signals = InputSignals::new();
        assert!(!signals.record(ScreensaverLifecycle::Inactive, UserInput::Mouse));
        assert!(signals.take_activity());
        assert!(!signals.take_dismissal());

        assert!(!signals.record(ScreensaverLifecycle::Active, UserInput::Mouse));
        assert!(!signals.take_activity());
        assert!(!signals.take_dismissal());
        assert!(!signals.take_cursor_motion());

        assert!(!signals.record(ScreensaverLifecycle::Active, UserInput::MouseMotion));
        assert!(signals.take_cursor_motion());
        assert!(!signals.take_dismissal());

        assert!(signals.record(ScreensaverLifecycle::Active, UserInput::Keyboard));
        assert!(signals.take_dismissal());
        assert!(!signals.take_activity());
    }

    #[test]
    fn display_roles_use_the_actual_primary_designation() {
        assert_eq!(
            desired_display_roles(&[screen(7, false), screen(3, true)]),
            vec![(7, false), (3, true)]
        );
    }

    #[test]
    fn ghostty_launch_uses_a_borderless_window_and_one_shell_command() {
        let command = "cmatrix -b | sed 's/x/y/'";
        let args = ghostty_launch_arguments("i3osx-screensaver:test", command);
        assert!(args.contains(&"--title=i3osx-screensaver:test".to_string()));
        assert!(args.contains(&"--window-decoration=none".to_string()));
        assert!(args.contains(&"--theme=Gruber Darker".to_string()));
        assert_eq!(
            args.iter()
                .filter(|argument| argument.starts_with("--theme"))
                .count(),
            1
        );
        assert!(!args.iter().any(|argument| argument.contains("fullscreen")));
        assert!(!args.iter().any(|argument| argument == "-e"));
        assert!(args.contains(
            &"--command=/bin/sh -lc 'cmatrix -b | sed '\"'\"'s/x/y/'\"'\"''".to_string()
        ));
    }

    #[test]
    fn stable_active_displays_keep_secondary_covers_only() {
        assert!(!needs_black_cover(true, true, false));
        assert!(needs_black_cover(false, true, false));
    }

    #[test]
    fn primary_change_is_covered_until_ghostty_has_moved() {
        assert!(needs_black_cover(true, true, true));
        assert!(needs_black_cover(false, true, true));
        assert!(needs_black_cover(true, false, false));
    }

    #[test]
    fn cursor_hides_only_after_idle_delay_and_can_hide_again_after_motion() {
        assert!(!should_hide_cursor(false, Duration::ZERO));
        assert!(!should_hide_cursor(
            false,
            CURSOR_HIDE_DELAY - Duration::from_millis(1)
        ));
        assert!(should_hide_cursor(false, CURSOR_HIDE_DELAY));
        assert!(!should_hide_cursor(true, CURSOR_HIDE_DELAY));
        assert_eq!(
            cursor_update_action(false, Duration::ZERO),
            CursorUpdateAction::None
        );
        assert_eq!(
            cursor_update_action(false, CURSOR_HIDE_DELAY),
            CursorUpdateAction::Hide
        );
        assert_eq!(
            cursor_update_action(true, Duration::ZERO),
            CursorUpdateAction::ReassertHidden
        );
    }

    #[test]
    fn dismissal_waits_for_exit_and_escalates_after_the_grace_period() {
        assert!(!dismissal_is_complete(Duration::ZERO, false, false));
        assert!(!dismissal_is_complete(DISMISS_DISCOVERY_GRACE, true, false));
        assert!(dismissal_is_complete(DISMISS_DISCOVERY_GRACE, false, false));
        assert!(!should_escalate_dismissal(
            TERMINATION_GRACE - Duration::from_millis(1),
            true
        ));
        assert!(should_escalate_dismissal(TERMINATION_GRACE, true));
        assert!(!should_escalate_dismissal(TERMINATION_GRACE, false));
    }

    #[test]
    fn process_exit_requires_cleanup_only_for_an_active_session() {
        assert!(should_cleanup_for_process_exit(
            ScreensaverLifecycle::Active,
            false
        ));
        assert!(!should_cleanup_for_process_exit(
            ScreensaverLifecycle::Active,
            true
        ));
        assert!(!should_cleanup_for_process_exit(
            ScreensaverLifecycle::Inactive,
            false
        ));
    }
}
