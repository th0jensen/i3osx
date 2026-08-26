use crate::model::{Frame, ScreenInfo};
use crate::native::*;
use crate::overlay::{
    clear_subviews, i3_focused_background, i3_focused_border, i3_focused_text,
    i3_unfocused_background, i3_unfocused_border, i3_unfocused_text,
    set_centered_tab_title_with_baseline, tab_title_font,
};
use block::ConcreteBlock;
use cocoa::base::{NO, YES, id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use libc::{AF_INET, c_char, c_int, freeifaddrs, getifaddrs, ifaddrs, sockaddr_in};
use objc::{class, msg_send, sel, sel_impl};
use std::cell::RefCell;
use std::env;
use std::ffi::CString;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const DEFAULT_HEIGHT: f64 = 26.0;
const SPACE_BUTTON_WIDTH: f64 = 23.0;
const WIDE_SPACE_BUTTON_WIDTH: f64 = 29.0;
const SPACE_TEXT_BASELINE_OFFSET: f64 = -1.0;
const STATUS_TEXT_BASELINE_OFFSET: f64 = -2.0;
const STATUS_HORIZONTAL_PADDING: f64 = 2.0;
const STATUS_SEPARATOR_WIDTH: f64 = 7.0;
const STATUS_REFRESH_INTERVAL: f64 = 5.0;

unsafe fn spacebar_font() -> id {
    static mut FONT: id = nil;
    if FONT == nil {
        FONT = msg_send![tab_title_font(), fontWithSize: 12.0_f64];
        let _: id = msg_send![FONT, retain];
    }
    FONT
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct StatusSnapshot {
    cpu_temperature_available: u8,
    local_ipv4_available: u8,
    root_disk_available: u8,
    load_average_available: u8,
    battery_present: u8,
    battery_charging: u8,
    battery_percent: u8,
    reserved: u8,
    cpu_temperature_celsius: f64,
    root_disk_available_bytes: u64,
    load_average_1m: f64,
    local_ipv4: [c_char; 16],
    battery_current_capacity_mah: u32,
    battery_design_capacity_mah: u32,
}

#[derive(Clone, Copy)]
struct StatusRenderState {
    snapshot: StatusSnapshot,
    clock_timestamp: f64,
}

struct SpacebarPanel {
    display_id: u32,
    panel: id,
    content: id,
}

impl Drop for SpacebarPanel {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.panel, orderOut: nil];
            let _: () = msg_send![self.content, release];
            let _: () = msg_send![self.panel, release];
        }
    }
}

static PANELS_VISIBLE: AtomicBool = AtomicBool::new(true);

thread_local! {
    static PANELS: RefCell<Vec<SpacebarPanel>> = const { RefCell::new(Vec::new()) };
    static STATUS_STATE: std::cell::Cell<Option<StatusRenderState>> = const { std::cell::Cell::new(None) };
}

fn status_boundary_at_or_before(timestamp: f64) -> f64 {
    (timestamp / STATUS_REFRESH_INTERVAL).floor() * STATUS_REFRESH_INTERVAL
}

fn next_status_boundary(timestamp: f64) -> f64 {
    status_boundary_at_or_before(timestamp) + STATUS_REFRESH_INTERVAL
}

fn battery_design_percent(current_capacity_mah: u32, design_capacity_mah: u32) -> Option<u8> {
    if design_capacity_mah == 0 {
        return None;
    }
    Some(
        ((current_capacity_mah as f64 / design_capacity_mah as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8,
    )
}

fn get_tailscale_ip() -> Option<String> {
    unsafe {
        let mut ifap: *mut ifaddrs = std::ptr::null_mut();
        if getifaddrs(&mut ifap) != 0 {
            return None;
        }
        let mut result = None;
        let mut cur = ifap;
        while !cur.is_null() {
            let addr = (*cur).ifa_addr;
            if !addr.is_null() && (*addr).sa_family == AF_INET as u8 {
                let sin = addr as *const sockaddr_in;
                let octets = (*sin).sin_addr.s_addr.to_ne_bytes();
                if octets[0] == 100 && (octets[1] & 0xc0) == 64 {
                    result = Some(format!(
                        "{}.{}.{}.{}",
                        octets[0], octets[1], octets[2], octets[3]
                    ));
                    break;
                }
            }
            cur = (*cur).ifa_next;
        }
        freeifaddrs(ifap);
        result
    }
}

unsafe fn update_status_state() -> StatusRenderState {
    let mut snapshot = StatusSnapshot::default();
    spacebar_embedded_status_snapshot(&mut snapshot);
    let now: id = msg_send![class!(NSDate), date];
    let timestamp: f64 = msg_send![now, timeIntervalSince1970];
    let state = StatusRenderState {
        snapshot,
        clock_timestamp: status_boundary_at_or_before(timestamp),
    };
    STATUS_STATE.with(|status| status.set(Some(state)));
    state
}

unsafe fn status_state() -> StatusRenderState {
    STATUS_STATE
        .with(std::cell::Cell::get)
        .unwrap_or_else(|| update_status_state())
}

fn status_frame(x: f64, width: f64, bar_height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, 0.0), NSSize::new(width, bar_height))
}

unsafe fn status_text_field(text: &str, color: id, frame: NSRect) -> id {
    let button: id = msg_send![class!(NSButton), alloc];
    let button: id = msg_send![button, initWithFrame: frame];
    let _: () = msg_send![button, setBordered: NO];
    let _: () = msg_send![button, setEnabled: YES];
    let _: () = msg_send![button, setFont: spacebar_font()];
    let _: () = msg_send![button, setAlignment: 1_i64];
    set_centered_tab_title_with_baseline(
        button,
        text,
        spacebar_font(),
        color,
        STATUS_TEXT_BASELINE_OFFSET,
    );
    let _: () = msg_send![button, setContentTintColor: color];
    button
}

unsafe fn measured_status_width(view: id) -> f64 {
    let size: NSSize = msg_send![view, fittingSize];
    (size.width + STATUS_HORIZONTAL_PADDING).ceil()
}

fn status_module_frames(bar_width: f64, left_edge: f64, widths: &[f64]) -> Vec<Option<NSRect>> {
    let available = (bar_width - left_edge).max(0.0);
    let mut selected = Vec::new();
    let mut used = 0.0;
    for index in (0..widths.len()).rev() {
        let addition = widths[index]
            + if selected.is_empty() {
                0.0
            } else {
                STATUS_SEPARATOR_WIDTH
            };
        if used + addition > available {
            break;
        }
        used += addition;
        selected.push(index);
    }

    let mut frames = vec![None; widths.len()];
    let mut x = bar_width - used;
    for index in selected.into_iter().rev() {
        frames[index] = Some(status_frame(x, widths[index], DEFAULT_HEIGHT));
        x += widths[index] + STATUS_SEPARATOR_WIDTH;
    }
    frames
}

fn display_is_connected(display_id: u32, connected_display_ids: &[u32]) -> bool {
    connected_display_ids.contains(&display_id)
}

unsafe fn create_panel(screen: ScreenInfo) -> SpacebarPanel {
    let frame = ns_rect_from_ax_frame(Frame {
        x: screen.physical_frame.x,
        y: screen.physical_frame.y + screen.physical_frame.height - DEFAULT_HEIGHT,
        width: screen.physical_frame.width,
        height: DEFAULT_HEIGHT,
    });
    let panel: id = msg_send![class!(NSPanel), alloc];
    let panel: id = msg_send![panel, initWithContentRect: frame styleMask: NS_WINDOW_STYLE_MASK_BORDERLESS | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL backing: NS_BACKING_STORE_BUFFERED defer: NO];
    let _: () = msg_send![panel, setOpaque: YES];
    let _: () = msg_send![panel, setHasShadow: NO];
    let _: () = msg_send![panel, setIgnoresMouseEvents: YES];
    let _: () = msg_send![panel, setHidesOnDeactivate: NO];
    let _: () = msg_send![panel, setReleasedWhenClosed: NO];
    let _: () = msg_send![panel, setLevel: NS_FLOATING_WINDOW_LEVEL + 1];
    let _: () = msg_send![panel, setCollectionBehavior: chrome_panel_collection_behavior()];
    let content: id = msg_send![class!(NSView), alloc];
    let content: id =
        msg_send![content, initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), frame.size)];
    let _: () = msg_send![content, setWantsLayer: YES];
    let layer: id = msg_send![content, layer];
    let black: id = msg_send![class!(NSColor), blackColor];
    let black_cg: id = msg_send![black, CGColor];
    let _: () = msg_send![layer, setBackgroundColor: black_cg];
    let _: () = msg_send![panel, setContentView: content];
    SpacebarPanel {
        display_id: screen.display_id,
        panel,
        content,
    }
}

unsafe fn render_panel(panel: &SpacebarPanel, screen: ScreenInfo, state: StatusRenderState) {
    let snapshot = state.snapshot;
    let frame = ns_rect_from_ax_frame(Frame {
        x: screen.physical_frame.x,
        y: screen.physical_frame.y + screen.physical_frame.height - DEFAULT_HEIGHT,
        width: screen.physical_frame.width,
        height: DEFAULT_HEIGHT,
    });
    let _: () = msg_send![panel.panel, setFrame: frame display: NO];
    let _: () = msg_send![panel.content, setFrame: NSRect::new(NSPoint::new(0.0, 0.0), frame.size)];
    clear_subviews(panel.content);

    let mut left = 0.0;
    for (index, active) in display_space_indices(screen.display_id) {
        let width = if index >= 10 {
            WIDE_SPACE_BUTTON_WIDTH
        } else {
            SPACE_BUTTON_WIDTH
        };
        let button: id = msg_send![class!(NSButton), alloc];
        let button: id = msg_send![button, initWithFrame: NSRect::new(NSPoint::new(left, 0.0), NSSize::new(width, DEFAULT_HEIGHT))];
        let title = NSString::alloc(nil).init_str(&index.to_string());
        let _: () = msg_send![button, setTitle: title];
        let _: () = msg_send![title, release];
        let _: () = msg_send![button, setFont: spacebar_font()];
        let _: () = msg_send![button, setBordered: NO];
        let _: () = msg_send![button, setEnabled: YES];
        let _: () = msg_send![button, setWantsLayer: YES];
        let layer: id = msg_send![button, layer];
        let background = if active {
            i3_focused_background()
        } else {
            i3_unfocused_background()
        };
        let border = if active {
            i3_focused_border()
        } else {
            i3_unfocused_border()
        };
        let text = if active {
            i3_focused_text()
        } else {
            i3_unfocused_text()
        };
        let background_cg: id = msg_send![background, CGColor];
        let border_cg: id = msg_send![border, CGColor];
        let _: () = msg_send![layer, setBackgroundColor: background_cg];
        let _: () = msg_send![layer, setBorderColor: border_cg];
        let _: () = msg_send![layer, setBorderWidth: 1.0_f64];
        set_centered_tab_title_with_baseline(
            button,
            &index.to_string(),
            spacebar_font(),
            text,
            SPACE_TEXT_BASELINE_OFFSET,
        );
        let _: () = msg_send![button, setContentTintColor: text];
        let _: () = msg_send![panel.content, addSubview: button];
        let _: () = msg_send![button, release];
        left += width;
    }

    let ip = if snapshot.local_ipv4_available != 0 {
        std::ffi::CStr::from_ptr(snapshot.local_ipv4.as_ptr())
            .to_string_lossy()
            .into_owned()
    } else {
        "down".into()
    };
    let battery_percent = battery_design_percent(
        snapshot.battery_current_capacity_mah,
        snapshot.battery_design_capacity_mah,
    );
    let tailscale_ip = get_tailscale_ip();
    let mut modules: Vec<(String, id)> = Vec::new();
    modules.push((
        if let Some(ref ip) = tailscale_ip {
            format!("Tailscale: {ip}")
        } else {
            "Tailscale: down".into()
        },
        if tailscale_ip.is_some() {
            msg_send![class!(NSColor), greenColor]
        } else {
            msg_send![class!(NSColor), redColor]
        },
    ));
    modules.push((
        if snapshot.cpu_temperature_available != 0 {
            format!("Coffee: {:.0} °C", snapshot.cpu_temperature_celsius)
        } else {
            "Coffee: n/a".into()
        },
        if snapshot.cpu_temperature_available != 0 && snapshot.cpu_temperature_celsius < 75.0 {
            i3_focused_text()
        } else {
            msg_send![class!(NSColor), redColor]
        },
    ));
    modules.push((
        if snapshot.root_disk_available != 0 {
            format!(
                "Homework Folder: {:.1} GiB",
                snapshot.root_disk_available_bytes as f64 / 1_073_741_824.0
            )
        } else {
            "Homework Folder: n/a".into()
        },
        i3_focused_text(),
    ));
    modules.push((
        if snapshot.local_ipv4_available != 0 {
            format!("Leaked IP: {ip}")
        } else {
            "Internet: down".into()
        },
        if snapshot.local_ipv4_available != 0 {
            msg_send![class!(NSColor), greenColor]
        } else {
            msg_send![class!(NSColor), redColor]
        },
    ));
    if snapshot.battery_present != 0
        && let Some(battery_percent) = battery_percent
    {
        modules.push((
            format!(
                "Fairy Dust: {}% {}",
                battery_percent,
                if snapshot.battery_charging != 0 {
                    "AC"
                } else {
                    "BAT"
                }
            ),
            if snapshot.battery_charging != 0 {
                msg_send![class!(NSColor), greenColor]
            } else if battery_percent <= 30 {
                msg_send![class!(NSColor), redColor]
            } else {
                i3_focused_text()
            },
        ));
    }
    modules.push((
        if snapshot.load_average_available != 0 {
            format!("Hot Loads: {:.2}", snapshot.load_average_1m)
        } else {
            "Hot Loads: n/a".into()
        },
        if snapshot.load_average_available != 0 && snapshot.load_average_1m < 5.0 {
            i3_focused_text()
        } else {
            msg_send![class!(NSColor), redColor]
        },
    ));
    let formatter: id = msg_send![class!(NSDateFormatter), alloc];
    let formatter: id = msg_send![formatter, init];
    let format = NSString::alloc(nil).init_str("yyyy-MM-dd HH:mm:ss");
    let _: () = msg_send![formatter, setDateFormat: format];
    let _: () = msg_send![format, release];
    let clock_date: id =
        msg_send![class!(NSDate), dateWithTimeIntervalSince1970: state.clock_timestamp];
    let date: id = msg_send![formatter, stringFromDate: clock_date];
    modules.push((
        crate::native::nsstring_to_string(date).unwrap_or_default(),
        i3_focused_text(),
    ));
    let _: () = msg_send![formatter, release];

    let views: Vec<id> = modules
        .iter()
        .map(|(text, color)| {
            status_text_field(text, *color, status_frame(0.0, 1.0, DEFAULT_HEIGHT))
        })
        .collect();
    let widths: Vec<f64> = views
        .iter()
        .map(|view| measured_status_width(*view))
        .collect();
    let module_frames = status_module_frames(frame.size.width, left, &widths);
    let mut previous_right = None;
    for (view, module_frame) in views.into_iter().zip(module_frames) {
        let Some(module_frame) = module_frame else {
            let _: () = msg_send![view, release];
            continue;
        };
        if let Some(right) = previous_right {
            let separator = status_text_field(
                "|",
                i3_unfocused_text(),
                status_frame(
                    module_frame.origin.x - STATUS_SEPARATOR_WIDTH,
                    STATUS_SEPARATOR_WIDTH,
                    DEFAULT_HEIGHT,
                ),
            );
            let _: () = msg_send![panel.content, addSubview: separator];
            let _: () = msg_send![separator, release];
            debug_assert!(module_frame.origin.x >= right + STATUS_SEPARATOR_WIDTH);
        }
        let _: () = msg_send![view, setFrame: module_frame];
        let _: () = msg_send![panel.content, addSubview: view];
        let _: () = msg_send![view, release];
        previous_right = Some(module_frame.origin.x + module_frame.size.width);
    }
}

pub(crate) unsafe fn refresh_panels() {
    let screens = screen_infos();
    let state = status_state();
    PANELS.with(|panels| {
        let mut panels = panels.borrow_mut();
        let connected_display_ids: Vec<u32> =
            screens.iter().map(|screen| screen.display_id).collect();
        panels.retain(|panel| display_is_connected(panel.display_id, &connected_display_ids));
        for screen in screens.iter().copied() {
            if !panels
                .iter()
                .any(|panel| panel.display_id == screen.display_id)
            {
                panels.push(create_panel(screen));
            }
        }
        let visible = PANELS_VISIBLE.load(Ordering::Acquire);
        for panel in panels.iter() {
            if let Some(screen) = screens
                .iter()
                .find(|screen| screen.display_id == panel.display_id)
            {
                render_panel(panel, *screen, state);
                if visible {
                    let _: () = msg_send![panel.panel, orderFrontRegardless];
                } else {
                    let _: () = msg_send![panel.panel, orderOut: nil];
                }
            }
        }
    });
}

unsafe fn install_refresh_timer() {
    let block = ConcreteBlock::new(|_: id| unsafe {
        update_status_state();
        refresh_panels();
    })
    .copy();
    let timer: id = msg_send![class!(NSTimer), scheduledTimerWithTimeInterval: STATUS_REFRESH_INTERVAL repeats: YES block: &*block];
    let now: id = msg_send![class!(NSDate), date];
    let timestamp: f64 = msg_send![now, timeIntervalSince1970];
    let first_fire: id =
        msg_send![class!(NSDate), dateWithTimeIntervalSince1970: next_status_boundary(timestamp)];
    let _: () = msg_send![timer, setFireDate: first_fire];
    Box::leak(Box::new(block));
}

unsafe extern "C" {
    fn spacebar_embedded_init() -> bool;
    fn spacebar_embedded_configure(argc: c_int, argv: *const *const c_char);
    fn spacebar_embedded_begin_headless() -> bool;
    fn spacebar_embedded_status_snapshot(snapshot: *mut StatusSnapshot) -> bool;
}

#[derive(Debug, Default, Eq, PartialEq)]
struct ParsedSpacebarConfig {
    commands: Vec<Vec<String>>,
    bottom_padding: u32,
}

pub(crate) fn config_path() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config/spacebar/spacebarrc")
}

pub(crate) unsafe fn start() -> f64 {
    PANELS_VISIBLE.store(true, Ordering::Release);
    let parsed = load_config();
    if !spacebar_embedded_init() {
        eprintln!("i3osx: failed to initialize embedded Spacebar");
        return 0.0;
    }

    apply_commands(&parsed.commands);
    if !spacebar_embedded_begin_headless() {
        eprintln!("i3osx: failed to start embedded Spacebar data provider");
        return 0.0;
    }
    refresh_panels();
    install_refresh_timer();

    eprintln!(
        "i3osx: Rust Spacebar panels started from {} on all displays (bottom padding={})",
        config_path().display(),
        parsed.bottom_padding
    );
    f64::from(parsed.bottom_padding)
}

pub(crate) unsafe fn hide_panels() {
    PANELS_VISIBLE.store(false, Ordering::Release);
    PANELS.with(|panels| {
        for panel in panels.borrow().iter() {
            let _: () = msg_send![panel.panel, orderOut: nil];
        }
    });
}

pub(crate) unsafe fn show_panels() {
    PANELS_VISIBLE.store(true, Ordering::Release);
    refresh_panels();
}

pub(crate) unsafe fn reload() -> f64 {
    let parsed = load_config();
    apply_commands(&parsed.commands);
    eprintln!(
        "i3osx: reloaded embedded Spacebar config from {} (bottom padding={})",
        config_path().display(),
        parsed.bottom_padding
    );
    f64::from(parsed.bottom_padding)
}

fn load_config() -> ParsedSpacebarConfig {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(contents) => parse_config(&contents),
        Err(error) => {
            eprintln!(
                "i3osx: failed to read Spacebar config {}: {}; using embedded defaults",
                path.display(),
                error
            );
            ParsedSpacebarConfig {
                commands: vec![vec!["display".to_string(), "all".to_string()]],
                bottom_padding: 0,
            }
        }
    }
}

unsafe fn apply_commands(commands: &[Vec<String>]) {
    for command in commands {
        let Ok(arguments): Result<Vec<CString>, _> = command
            .iter()
            .map(|argument| CString::new(argument.as_str()))
            .collect()
        else {
            eprintln!("i3osx: ignored Spacebar config command containing a NUL byte");
            continue;
        };
        let pointers: Vec<*const c_char> =
            arguments.iter().map(|argument| argument.as_ptr()).collect();
        spacebar_embedded_configure(pointers.len() as c_int, pointers.as_ptr());
    }
}

fn parse_config(contents: &str) -> ParsedSpacebarConfig {
    let mut commands = Vec::new();
    let mut position = "top".to_string();
    let mut height = DEFAULT_HEIGHT;

    for line in contents.lines() {
        let Some(tokens) = shell_tokens(line) else {
            continue;
        };
        if tokens.len() < 5
            || tokens[0]
                .rsplit('/')
                .next()
                .is_none_or(|command| command != "spacebar")
            || !matches!(tokens[1].as_str(), "-m" | "--message")
            || tokens[2] != "config"
        {
            continue;
        }

        let command = tokens[3..].to_vec();
        match command.as_slice() {
            [setting, value, ..] if setting == "position" => position = value.clone(),
            [setting, value, ..] if setting == "height" => {
                if let Ok(value) = value.parse::<f64>()
                    && value.is_finite()
                    && value >= 0.0
                {
                    height = value;
                }
            }
            _ => {}
        }
        commands.push(command);
    }

    commands.retain(|command| command.first().is_none_or(|setting| setting != "display"));
    commands.push(vec!["display".to_string(), "all".to_string()]);

    ParsedSpacebarConfig {
        commands,
        bottom_padding: if position == "bottom" {
            height.round().clamp(0.0, u32::MAX as f64) as u32
        } else {
            0
        },
    }
}

fn shell_tokens(line: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;

    for character in line.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            } else {
                current.push(character);
            }
            continue;
        }
        match character {
            '\'' | '"' => quote = Some(character),
            '#' => break,
            character if character.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }

    if escaped || quote.is_some() {
        return None;
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    (!tokens.is_empty()).then_some(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_status_snapshot_matches_the_embedded_c_layout() {
        assert_eq!(std::mem::size_of::<StatusSnapshot>(), 56);
    }

    #[test]
    fn battery_percentage_uses_design_capacity_mah() {
        assert_eq!(battery_design_percent(4_000, 5_000), Some(80));
        assert_eq!(battery_design_percent(5_500, 5_000), Some(100));
        assert_eq!(battery_design_percent(4_000, 0), None);
    }

    #[test]
    fn right_status_spacing_remains_separated_but_compact() {
        assert!(STATUS_SEPARATOR_WIDTH > 0.0);
        assert!(STATUS_SEPARATOR_WIDTH <= 7.0);
        assert!(STATUS_HORIZONTAL_PADDING <= 2.0);
    }

    #[test]
    fn status_refresh_is_anchored_to_five_second_wall_clock_boundaries() {
        assert_eq!(status_boundary_at_or_before(12.9), 10.0);
        assert_eq!(next_status_boundary(12.9), 15.0);
        assert_eq!(status_boundary_at_or_before(15.0), 15.0);
        assert_eq!(next_status_boundary(15.0), 20.0);
    }

    #[test]
    fn status_modules_stay_inside_the_current_display_width() {
        let frames = status_module_frames(320.0, 80.0, &[120.0, 90.0, 70.0]);
        let visible: Vec<NSRect> = frames.into_iter().flatten().collect();

        assert!(!visible.is_empty());
        assert!(visible.iter().all(|frame| frame.origin.x >= 80.0));
        assert!(
            visible
                .iter()
                .all(|frame| frame.origin.x + frame.size.width <= 320.0)
        );
        let last = visible.last().unwrap();
        assert_eq!(last.origin.x + last.size.width, 320.0);
    }

    #[test]
    fn disconnected_display_panels_are_not_retained() {
        assert!(display_is_connected(1, &[1]));
        assert!(!display_is_connected(2, &[1]));
    }

    #[test]
    fn text_baselines_are_aligned_without_moving_module_frames() {
        let frame = status_frame(10.0, 80.0, DEFAULT_HEIGHT);

        assert_eq!(SPACE_TEXT_BASELINE_OFFSET, -1.0);
        assert_eq!(STATUS_TEXT_BASELINE_OFFSET, -2.0);
        assert_eq!(frame.origin.y, 0.0);
        assert_eq!(frame.size.height, DEFAULT_HEIGHT);
    }

    #[test]
    fn reads_bottom_padding_from_spacebar_position_and_height() {
        let parsed = parse_config(
            r#"
            spacebar -m config position bottom
            spacebar -m config height 34
            "#,
        );

        assert_eq!(parsed.bottom_padding, 34);
        assert_eq!(parsed.commands.last().unwrap(), &["display", "all"]);
    }

    #[test]
    fn top_spacebar_does_not_reserve_bottom_padding() {
        let parsed = parse_config(
            r#"
            spacebar -m config height 30
            spacebar -m config position top
            "#,
        );

        assert_eq!(parsed.bottom_padding, 0);
    }

    #[test]
    fn parses_quoted_commands_and_forces_all_displays() {
        let parsed = parse_config(
            r#"
            /tmp/spacebar -m config right_shell_command "printf 'hello world'"
            spacebar -m config display main
            "#,
        );

        assert_eq!(
            parsed.commands[0],
            ["right_shell_command", "printf 'hello world'"]
        );
        assert_eq!(parsed.commands[1], ["display", "all"]);
    }

    #[test]
    fn preserves_i3_style_status_and_workspace_commands() {
        let parsed = parse_config(
            r#"
            spacebar -m config cpu_temperature on
            spacebar -m config network on
            spacebar -m config disk on
            spacebar -m config power on
            spacebar -m config load on
            spacebar -m config padding_left 0
            spacebar -m config padding_right 0
            spacebar -m config spacing_left 0
            spacebar -m config spacing_right 0
            spacebar -m config space_icon_strip 1 2 3 4 5 6 7 8 9 10
            "#,
        );

        assert!(
            parsed
                .commands
                .contains(&vec!["cpu_temperature".into(), "on".into()])
        );
        assert!(
            parsed
                .commands
                .contains(&vec!["network".into(), "on".into()])
        );
        assert!(
            parsed
                .commands
                .contains(&vec!["network".into(), "on".into()])
        );
        assert!(parsed.commands.contains(&vec!["disk".into(), "on".into()]));
        assert!(parsed.commands.contains(&vec!["power".into(), "on".into()]));
        for setting in [
            "padding_left",
            "padding_right",
            "spacing_left",
            "spacing_right",
        ] {
            assert!(parsed.commands.contains(&vec![setting.into(), "0".into()]));
        }
        assert!(parsed.commands.contains(&vec![
            "space_icon_strip".into(),
            "1".into(),
            "2".into(),
            "3".into(),
            "4".into(),
            "5".into(),
            "6".into(),
            "7".into(),
            "8".into(),
            "9".into(),
            "10".into(),
        ]));
        assert_eq!(parsed.commands.last().unwrap(), &["display", "all"]);
    }

    #[test]
    fn malformed_lines_are_ignored() {
        let parsed = parse_config(
            r#"
            # comment
            echo "spacebar configuration loaded"
            spacebar -m config height nope
            spacebar -m config clock_format "unterminated
            "#,
        );

        assert_eq!(parsed.bottom_padding, 0);
        assert_eq!(parsed.commands.last().unwrap(), &["display", "all"]);
    }
}
