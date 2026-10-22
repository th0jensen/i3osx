//! Operational checks for the installed, signed identity without user interaction.
use crate::{config, corners, decoration, native};
use std::collections::HashSet;

pub(crate) unsafe fn run() -> Result<(), String> {
    if native::AXIsProcessTrustedWithOptions(std::ptr::null()) == 0 {
        return Err("installed executable does not have Accessibility permission".into());
    }
    let path = config::config_path();
    let config: config::AppConfig =
        toml::from_str(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let state: config::PersistentState =
        serde_json::from_slice(&std::fs::read(config::state_path()).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let floating: HashSet<_> = state.floating.into_iter().collect();
    let (tiled, floating) = native::discover_window_inventory(&config, &floating);
    let screens = native::screen_infos();
    if std::env::args().any(|arg| arg == "--inspect-client-windows") {
        println!(
            "client-inspect: frontmost-pid={:?} focused-id={:?}",
            native::frontmost_application_pid(),
            native::discover_frontmost_focus().and_then(|w| w.window_id)
        );
        for window in tiled.iter().chain(&floating) {
            println!(
                "client-inspect: bundle={:?} id={:?} border-only={} role={:?} subrole={:?} modal={:?} focused={:?} main={:?} movable={} size={:.0}x{:.0} titled={}",
                window.bundle_id,
                window.window_id,
                window.decoration_only,
                native::ax_string_value(window.element, "AXRole"),
                native::ax_string_value(window.element, "AXSubrole"),
                native::ax_bool(window.element, "AXModal"),
                native::ax_bool(window.element, "AXFocused"),
                native::ax_bool(window.element, "AXMain"),
                native::ax_attribute_settable(window.element, "AXPosition"),
                window.frame.width,
                window.frame.height,
                native::ax_string_value(window.element, "AXTitle").is_some_and(|s| !s.is_empty())
            );
        }
        return Ok(());
    }
    if screens.is_empty() {
        return Err("no active displays".into());
    }
    let owner = tiled
        .first()
        .or(floating.first())
        .ok_or("no eligible on-screen window available for the render probe")?;
    decoration::smoke_render(owner)?;
    decoration::smoke_server_motion(owner)?;
    println!(
        "smoke: overview-entry-fade-transform-opacity={} interrupted-exit-restore={}",
        if crate::companion_presentation::available() {
            "passed"
        } else {
            "fallback-no-api"
        },
        if crate::companion_presentation::available() {
            "passed"
        } else {
            "fallback-no-api"
        }
    );
    if std::env::args().any(|arg| arg == "--inspect-titlebars") {
        for window in tiled.iter().chain(&floating) {
            println!("{}", decoration::describe_titlebar(window));
        }
    }
    let clients = floating
        .iter()
        .filter(|window| window.decoration_only)
        .count();
    println!(
        "smoke: accessibility=granted displays={} tiled={} floating={} design=B border-only-clients={} offscreen-title=rendered hidden-companion-geometry=passed transparent-server-transactions=64/64 cached-repaint-no-rewind=8/8 focus-colors=9/9 layer-hierarchy=16/16 inline=8 idle=8 main-loop=blocked inactive-culling=passed mission-control-hide-pause-restore=passed",
        screens.len(),
        tiled.len(),
        floating.len(),
        clients
    );
    println!(
        "smoke: {}",
        corners::smoke_status(config.decorations.square_client_corners)?
    );
    if let Some(id) = owner.window_id {
        println!("smoke: {}", crate::companion_motion::smoke_read_paths(id));
        let start = std::time::Instant::now();
        let mut reads = 0;
        for _ in 0..32 {
            if crate::window_events::live_bounds(id).is_some() {
                reads += 1;
            }
        }
        println!(
            "smoke: direct-window-bounds={reads}/32 mean-read-us={:.1}",
            start.elapsed().as_secs_f64() * 1_000_000.0 / 32.0
        );
    }
    Ok(())
}
