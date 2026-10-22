use crate::model::SplitOrientation;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const GHOSTTY_TOGGLE_SCRIPT: &str = "/Users/thomas/scripts/toggle-ghostty.sh";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct AppConfig {
    #[serde(default)]
    pub(crate) general: GeneralConfig,
    #[serde(default)]
    pub(crate) rules: Vec<WindowRule>,
    #[serde(default)]
    pub(crate) decorations: DecorationConfig,
    #[serde(default)]
    pub(crate) decoration_rules: Vec<DecorationRule>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct DecorationConfig {
    pub(crate) enabled: bool,
    pub(crate) floating_titlebar: bool,
    pub(crate) title_height_points: f64,
    pub(crate) border_width_points: f64,
    pub(crate) border_overlap_points: f64,
    pub(crate) titlebar_mode: TitlebarMode,
    pub(crate) corner_mode: CornerMode,
    pub(crate) corner_radius_points: f64,
}

impl Default for DecorationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            floating_titlebar: true,
            title_height_points: 22.0,
            border_width_points: 2.0,
            border_overlap_points: 0.0,
            titlebar_mode: TitlebarMode::Auto,
            // The global preference affects applications outside our decoration rules.
            // Enabling decorations alone must not opt into that experiment.
            corner_mode: CornerMode::Native,
            corner_radius_points: 0.25,
        }
    }
}

impl DecorationConfig {
    pub(crate) fn title_height(&self) -> f64 {
        finite_clamp(self.title_height_points, 22.0, 18.0, 48.0)
    }

    pub(crate) fn border_width(&self) -> f64 {
        finite_clamp(self.border_width_points, 2.0, 0.0, 8.0)
    }

    pub(crate) fn border_overlap(&self) -> f64 {
        finite_clamp(self.border_overlap_points, 0.0, 0.0, self.border_width())
    }

    pub(crate) fn corner_radius(&self) -> f64 {
        // Zero is AppKit's "not overridden" sentinel for this undocumented key.
        finite_clamp(self.corner_radius_points, 0.25, 0.001, 0.5)
    }
}

fn finite_clamp(value: f64, fallback: f64, min: f64, max: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TitlebarMode {
    #[default]
    Auto,
    External,
    Replace,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CornerMode {
    #[default]
    Native,
    SquareExperimental,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DecorationRule {
    pub(crate) bundle_id: Option<String>,
    pub(crate) title_contains: Option<String>,
    pub(crate) enabled: Option<bool>,
    pub(crate) titlebar_mode: Option<TitlebarMode>,
    // Explicitly measured full native titlebar height, including its controls.
    // Never infer this from an arbitrary toolbar or cover client content by default.
    pub(crate) native_titlebar_height: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct GeneralConfig {
    #[serde(default = "default_ghostty_toggle_script")]
    pub(crate) ghostty_toggle_script: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct WindowRule {
    pub(crate) action: RuleAction,
    pub(crate) bundle_id: Option<String>,
    pub(crate) app_name: Option<String>,
    pub(crate) title_contains: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RuleAction {
    Manage,
    Ignore,
    Floating,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct PersistentState {
    #[serde(default)]
    pub(crate) floating: Vec<PersistentWindowKey>,
    #[serde(default)]
    pub(crate) tab_order: Vec<PersistentWindowKey>,
    #[serde(default)]
    pub(crate) split_roots: Vec<Option<PersistentSplitNode>>,
    #[serde(default)]
    pub(crate) split_forests: Vec<Vec<PersistentSplitNode>>,
    #[serde(default)]
    pub(crate) floating_groups: Vec<Vec<PersistentWindowKey>>,
}

#[derive(Clone, Debug, Eq, Deserialize, Serialize)]
pub(crate) struct PersistentWindowKey {
    pub(crate) bundle_id: Option<String>,
    #[serde(default)]
    pub(crate) window_id: Option<u32>,
    pub(crate) title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) enum PersistentSplitNode {
    Leaf(PersistentWindowKey),
    Split {
        orientation: SplitOrientation,
        children: Vec<PersistentSplitNode>,
        #[serde(default)]
        weights: Option<Vec<f64>>,
    },
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            rules: default_rules(),
            decorations: DecorationConfig::default(),
            decoration_rules: Vec::new(),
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

pub(crate) fn default_ghostty_toggle_script() -> String {
    GHOSTTY_TOGGLE_SCRIPT.to_string()
}

pub(crate) fn default_rules() -> Vec<WindowRule> {
    vec![
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.finder".to_string()),
            app_name: None,
            title_contains: None,
        },
        WindowRule {
            action: RuleAction::Ignore,
            bundle_id: Some("com.apple.Terminal".to_string()),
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
        WindowRule {
            action: RuleAction::Manage,
            bundle_id: Some("com.valvesoftware.steam.helper".to_string()),
            app_name: None,
            title_contains: None,
        },
    ]
}

pub(crate) fn app_support_dir() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Library/Application Support/i3osx")
}

pub(crate) fn config_path() -> PathBuf {
    app_support_dir().join("config.toml")
}

pub(crate) fn state_path() -> PathBuf {
    app_support_dir().join("state.json")
}

pub(crate) fn ensure_app_files() {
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

pub(crate) fn load_config() -> AppConfig {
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

pub(crate) fn load_state() -> PersistentState {
    ensure_app_files();
    load_state_from_path(&state_path())
}

pub(crate) fn load_state_from_path(path: &Path) -> PersistentState {
    match fs::read_to_string(path) {
        Ok(contents) => match serde_json::from_str(&contents) {
            Ok(state) => state,
            Err(error) => recover_bad_state(path, &format!("failed to parse state: {error}")),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let state = PersistentState::default();
            if let Err(error) = write_state_file(path, &state) {
                eprintln!(
                    "i3osx: failed to create default state {}: {}",
                    path.display(),
                    error
                );
            }
            state
        }
        Err(error) => recover_bad_state(path, &format!("failed to read state: {error}")),
    }
}

pub(crate) fn recover_bad_state(path: &Path, reason: &str) -> PersistentState {
    let state = PersistentState::default();
    match backup_bad_state(path) {
        Ok(backup) => {
            eprintln!(
                "i3osx: {} {}; backed it up to {} and using defaults",
                reason,
                path.display(),
                backup.display()
            );
        }
        Err(error) => eprintln!(
            "i3osx: {} {}; failed to back it up: {}; using defaults",
            reason,
            path.display(),
            error
        ),
    }
    if let Err(error) = write_state_file(path, &state) {
        eprintln!(
            "i3osx: failed to recreate state {}: {}",
            path.display(),
            error
        );
    }
    state
}

pub(crate) fn backup_bad_state(path: &Path) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .ok_or_else(|| "state path has no file name".to_string())?;
    let mut suffix = 0;
    let backup = loop {
        let mut backup_name = file_name.to_os_string();
        if suffix == 0 {
            backup_name.push(".bad");
        } else {
            backup_name.push(format!(".bad.{suffix}"));
        }
        let candidate = path.with_file_name(backup_name);
        if !candidate.exists() {
            break candidate;
        }
        suffix += 1;
    };

    if let Err(rename_error) = fs::rename(path, &backup) {
        fs::copy(path, &backup).map_err(|copy_error| {
            format!("rename failed ({rename_error}); copy failed ({copy_error})")
        })?;
    }
    Ok(backup)
}

pub(crate) fn write_state_file(path: &Path, state: &PersistentState) -> Result<(), String> {
    let contents = serde_json::to_string_pretty(state)
        .map_err(|error| format!("failed to serialize state: {error}"))?;
    fs::write(path, contents).map_err(|error| error.to_string())
}

pub(crate) fn save_state(state: &PersistentState) {
    ensure_app_files();
    let path = state_path();
    if let Err(error) = write_state_file(&path, state) {
        eprintln!("i3osx: failed to write state {}: {}", path.display(), error);
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn default_rules_manage_the_steam_helper_accessory_app() {
        assert!(default_rules().iter().any(|rule| {
            rule.action == RuleAction::Manage
                && rule.bundle_id.as_deref() == Some("com.valvesoftware.steam.helper")
        }));
    }

    #[test]
    fn existing_configs_enable_decorations_without_opt_in_to_global_preferences() {
        let config: AppConfig =
            toml::from_str("[general]\nghostty_toggle_script = '/tmp/toggle'").unwrap();
        assert!(config.decorations.enabled);
        assert_eq!(config.decorations.corner_mode, CornerMode::Native);
        assert_eq!(config.decorations.titlebar_mode, TitlebarMode::Auto);
    }

    #[test]
    fn invalid_decoration_dimensions_cannot_create_unbounded_panels() {
        let config = DecorationConfig {
            title_height_points: f64::NAN,
            border_width_points: f64::INFINITY,
            ..Default::default()
        };
        assert_eq!(config.title_height(), 22.0);
        assert_eq!(config.border_width(), 2.0);
        let config = DecorationConfig {
            title_height_points: -10.0,
            border_width_points: 100.0,
            ..Default::default()
        };
        assert_eq!(config.title_height(), 18.0);
        assert_eq!(config.border_width(), 8.0);
    }

    #[test]
    fn corner_radius_stays_positive_and_overlap_stays_inside_the_border() {
        let config = DecorationConfig {
            corner_radius_points: 0.0,
            border_width_points: 1.0,
            border_overlap_points: 5.0,
            ..Default::default()
        };
        assert_eq!(config.corner_radius(), 0.001);
        assert_eq!(config.border_overlap(), 1.0);
        let config = DecorationConfig {
            corner_radius_points: f64::NAN,
            ..Default::default()
        };
        assert_eq!(config.corner_radius(), 0.25);
    }
}

#[cfg(test)]
mod state_file_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_state_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let dir = env::temp_dir().join(format!(
            "i3osx-state-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        dir.join("state.json")
    }

    fn remove_temp_state(path: &Path) {
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    fn assert_default_state(state: &PersistentState) {
        assert!(state.floating.is_empty());
        assert!(state.tab_order.is_empty());
        assert!(state.split_roots.is_empty());
        assert!(state.split_forests.is_empty());
    }

    #[test]
    fn state_fields_default_cleanly() {
        let state: PersistentState = serde_json::from_str("{}").unwrap();

        assert_default_state(&state);
    }

    #[test]
    fn legacy_split_roots_deserialize_without_split_forests() {
        let state: PersistentState = serde_json::from_str(
            r#"{
                "split_roots": [
                    {"Leaf": {"bundle_id": "com.example.old", "title": "Legacy"}},
                    null
                ]
            }"#,
        )
        .unwrap();

        assert_eq!(state.split_roots.len(), 2);
        assert!(matches!(
            &state.split_roots[0],
            Some(PersistentSplitNode::Leaf(PersistentWindowKey { title, .. }))
                if title == "Legacy"
        ));
        assert!(state.split_roots[1].is_none());
        assert!(state.split_forests.is_empty());
    }

    #[test]
    fn split_forests_round_trip_multiple_trees_per_screen() {
        let state = PersistentState {
            split_forests: vec![
                vec![
                    PersistentSplitNode::Leaf(PersistentWindowKey {
                        bundle_id: Some("com.example.one".to_string()),
                        window_id: Some(1),
                        title: "One".to_string(),
                    }),
                    PersistentSplitNode::Leaf(PersistentWindowKey {
                        bundle_id: Some("com.example.two".to_string()),
                        window_id: Some(2),
                        title: "Two".to_string(),
                    }),
                ],
                Vec::new(),
            ],
            ..PersistentState::default()
        };

        let serialized = serde_json::to_string(&state).unwrap();
        let restored: PersistentState = serde_json::from_str(&serialized).unwrap();

        assert_eq!(restored.split_forests.len(), 2);
        assert_eq!(restored.split_forests[0].len(), 2);
        assert!(restored.split_forests[1].is_empty());
        assert!(matches!(
            &restored.split_forests[0][1],
            PersistentSplitNode::Leaf(PersistentWindowKey {
                window_id: Some(2),
                title,
                ..
            }) if title == "Two"
        ));
    }

    #[test]
    fn missing_state_is_created_with_defaults() {
        let path = temp_state_path();

        assert_default_state(&load_state_from_path(&path));
        let recreated: PersistentState =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_default_state(&recreated);

        remove_temp_state(&path);
    }

    #[test]
    fn corrupt_state_is_backed_up_and_recreated() {
        let path = temp_state_path();
        fs::write(&path, "{not valid json").unwrap();
        fs::write(path.with_file_name("state.json.bad"), "older backup").unwrap();

        assert_default_state(&load_state_from_path(&path));
        assert_eq!(
            fs::read_to_string(path.with_file_name("state.json.bad.1")).unwrap(),
            "{not valid json"
        );
        let recreated: PersistentState =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_default_state(&recreated);

        remove_temp_state(&path);
    }

    #[test]
    fn non_utf8_state_is_backed_up_and_recreated() {
        let path = temp_state_path();
        fs::write(&path, [0xff, 0xfe]).unwrap();

        assert_default_state(&load_state_from_path(&path));
        assert_eq!(
            fs::read(path.with_file_name("state.json.bad")).unwrap(),
            [0xff, 0xfe]
        );
        assert!(
            serde_json::from_str::<PersistentState>(&fs::read_to_string(&path).unwrap()).is_ok()
        );

        remove_temp_state(&path);
    }
}
