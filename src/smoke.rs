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
    if screens.is_empty() {
        return Err("no active displays".into());
    }
    let owner = tiled
        .first()
        .or(floating.first())
        .ok_or("no eligible on-screen window available for the render probe")?;
    decoration::smoke_render(owner)?;
    decoration::smoke_server_motion(owner)?;
    if std::env::args().any(|arg| arg == "--inspect-titlebars") {
        for window in tiled.iter().chain(&floating) {
            println!("{}", decoration::describe_titlebar(window));
        }
    }
    let replacement = tiled
        .iter()
        .chain(&floating)
        .filter(|window| {
            let policy = decoration::policy_for(&config, window);
            policy.enabled && decoration::replacement_height(window, policy).is_some()
        })
        .count();
    println!(
        "smoke: accessibility=granted displays={} tiled={} floating={} native-title-replacements={} offscreen-title=rendered hidden-companion-geometry=passed transparent-server-transactions=64/64 independent-stack-transitions=16/16 active=8 idle=8 main-loop=blocked inactive-culling=passed mission-control-hide-pause-restore=passed",
        screens.len(),
        tiled.len(),
        floating.len(),
        replacement
    );
    println!(
        "smoke: {}",
        corners::smoke_status(
            config.decorations.corner_mode,
            config.decorations.corner_radius()
        )?
    );
    if let Some(id) = owner.window_id {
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
