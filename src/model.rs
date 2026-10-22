use crate::config::PersistentWindowKey;
use crate::native::{AXUIElementRef, ax_elements_equal};
use core_foundation::base::{CFRelease, CFRetain, CFTypeRef};
use libc::{c_double, pid_t};
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CGPoint {
    pub(crate) x: c_double,
    pub(crate) y: c_double,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CGSize {
    pub(crate) width: c_double,
    pub(crate) height: c_double,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Frame {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

#[derive(Clone, Copy)]
pub(crate) struct ScreenInfo {
    pub(crate) display_id: u32,
    pub(crate) frame: Frame,
    pub(crate) physical_frame: Frame,
}

#[derive(Clone, Debug)]
pub(crate) struct ChromeIdentity {
    pub(crate) key: WindowKey,
    pub(crate) frame: Frame,
}

#[derive(Clone, Debug, Eq)]
pub(crate) struct WindowKey {
    pub(crate) pid: pid_t,
    pub(crate) bundle_id: Option<String>,
    pub(crate) window_id: Option<u32>,
    pub(crate) title: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum SplitOrientation {
    Vertical,
    Horizontal,
}

impl SplitOrientation {
    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Vertical => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum SplitNode {
    Leaf(WindowKey),
    Split {
        orientation: SplitOrientation,
        children: Vec<SplitNode>,
        weights: Vec<f64>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct PendingSplit {
    pub(crate) anchor: WindowKey,
    pub(crate) orientation: SplitOrientation,
}

pub(crate) struct ManagedWindow {
    pub(crate) pid: pid_t,
    pub(crate) bundle_id: Option<String>,
    pub(crate) window_id: Option<u32>,
    pub(crate) title: String,
    pub(crate) frame: Frame,
    pub(crate) element: AXUIElementRef,
    pub(crate) manager_index: usize,
    pub(crate) decoration_only: bool,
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
            decoration_only: self.decoration_only,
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
    pub(crate) fn matches_runtime(&self, key: &WindowKey) -> bool {
        match (self.window_id, key.window_id) {
            (Some(persisted), Some(runtime)) => {
                persisted == runtime && self.bundle_id == key.bundle_id
            }
            _ => self.title == key.title && self.bundle_id == key.bundle_id,
        }
    }
}

impl WindowKey {
    pub(crate) fn persistent(&self) -> PersistentWindowKey {
        PersistentWindowKey {
            bundle_id: self.bundle_id.clone(),
            window_id: self.window_id,
            title: self.title.clone(),
        }
    }
}

const MAX_NORMALIZED_TITLE_CHARS: usize = 64;

pub(crate) fn normalize_window_title(
    title: &str,
    bundle_id: Option<&str>,
    application_name: Option<&str>,
) -> String {
    let application_label = application_label(bundle_id, application_name);
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let collapsed = strip_numeric_badges(&collapsed);
    let content = if is_browser_bundle(bundle_id) {
        browser_content_title(collapsed, application_label.as_deref(), application_name)
    } else {
        non_browser_content_title(collapsed, application_label.as_deref(), application_name)
    };

    let normalized = match application_label {
        Some(label)
            if content.is_empty()
                || content.eq_ignore_ascii_case("Untitled")
                || is_application_segment(&content, &label, application_name) =>
        {
            label
        }
        Some(label) => format!("{label}: {content}"),
        None => content,
    };
    concise_title(&normalized.to_lowercase())
}

fn application_label(bundle_id: Option<&str>, application_name: Option<&str>) -> Option<String> {
    bundle_id
        .and_then(|bundle_id| {
            bundle_id
                .rsplit('.')
                .find(|component| !component.is_empty())
        })
        .or_else(|| {
            application_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .map(str::to_string)
}

fn title_segments(title: &str) -> Vec<String> {
    let canonical = [" — ", " – ", " - ", " | ", " · "]
        .into_iter()
        .fold(title.to_string(), |title, separator| {
            title.replace(separator, "\n")
        });
    canonical
        .lines()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

fn browser_content_title(
    title: &str,
    application_label: Option<&str>,
    application_name: Option<&str>,
) -> String {
    let mut segments = title_segments(title);
    if segments.last().is_some_and(|segment| {
        application_label
            .is_some_and(|label| is_application_segment(segment, label, application_name))
    }) {
        segments.pop();
    }
    segments
        .last()
        .map(String::as_str)
        .map(strip_numeric_badges)
        .filter(|title| !title.is_empty())
        .unwrap_or("Untitled")
        .to_string()
}

fn non_browser_content_title(
    title: &str,
    application_label: Option<&str>,
    application_name: Option<&str>,
) -> String {
    let segments = title_segments(title);
    if segments.len() > 1
        && segments.last().is_some_and(|segment| {
            application_label
                .is_some_and(|label| is_application_segment(segment, label, application_name))
        })
    {
        return segments[0].to_string();
    }
    title.to_string()
}

fn is_application_segment(
    segment: &str,
    application_label: &str,
    application_name: Option<&str>,
) -> bool {
    let segment_words: Vec<String> = segment
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    [Some(application_label), application_name]
        .into_iter()
        .flatten()
        .any(|candidate| {
            let candidate_words: Vec<String> = candidate
                .split(|character: char| !character.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(str::to_ascii_lowercase)
                .collect();
            !candidate_words.is_empty()
                && segment_words
                    .windows(candidate_words.len())
                    .any(|words| words == candidate_words)
        })
}

fn is_browser_bundle(bundle_id: Option<&str>) -> bool {
    bundle_id.is_some_and(|bundle_id| {
        let bundle_id = bundle_id.to_ascii_lowercase();
        [
            "chrome",
            "chromium",
            "firefox",
            "safari",
            "brave",
            "edgemac",
            "opera",
            "vivaldi",
            "thebrowser",
            "browser",
            "dia",
        ]
        .iter()
        .any(|marker| bundle_id.contains(marker))
    })
}

fn strip_numeric_badges(title: &str) -> &str {
    let mut title = title.trim();
    loop {
        let Some(rest) = title.strip_prefix('(') else {
            break;
        };
        let Some(end) = rest.find(')') else {
            break;
        };
        if !rest[..end]
            .chars()
            .all(|character| character.is_ascii_digit())
        {
            break;
        }
        title = rest[end + 1..].trim_start();
    }
    title
}

fn concise_title(title: &str) -> String {
    let title = title.trim();
    if title.chars().count() <= MAX_NORMALIZED_TITLE_CHARS {
        return title.to_string();
    }
    let mut concise: String = title.chars().take(MAX_NORMALIZED_TITLE_CHARS - 1).collect();
    concise = concise.trim_end().to_string();
    concise.push('…');
    concise
}

#[cfg(test)]
mod title_normalization_tests {
    use super::*;

    #[test]
    fn browser_title_uses_stable_site_name_with_a_generic_application_prefix() {
        assert_eq!(
            normalize_window_title(
                "(12) Fix flaky tests - pull request #42 - GitHub - Google Chrome",
                Some("com.google.Chrome"),
                Some("Google Chrome"),
            ),
            "chrome: github"
        );
        assert_eq!(
            normalize_window_title(
                "An article with changing metadata — The Verge — Mozilla Firefox",
                Some("org.mozilla.firefox"),
                Some("Firefox"),
            ),
            "firefox: the verge"
        );
        assert_eq!(
            normalize_window_title(
                "Graphing Calculator",
                Some("com.apple.Safari"),
                Some("Safari"),
            ),
            "safari: graphing calculator"
        );
    }

    #[test]
    fn browser_suffix_is_removed_without_erasing_a_concise_title() {
        assert_eq!(
            normalize_window_title("ChatGPT | Dia", Some("company.thebrowser.dia"), Some("Dia"),),
            "dia: chatgpt"
        );
        assert_eq!(
            normalize_window_title(
                "New Tab - Google Chrome",
                Some("com.google.Chrome"),
                Some("Google Chrome"),
            ),
            "chrome: new tab"
        );
    }

    #[test]
    fn terminal_titles_use_the_same_application_prefix_and_suffix_reduction() {
        assert_eq!(
            normalize_window_title(
                "~/Developer/i3osx — cargo test — Ghostty",
                Some("com.mitchellh.ghostty"),
                Some("Ghostty"),
            ),
            "ghostty: ~/developer/i3osx"
        );
        assert_eq!(
            normalize_window_title(
                "ssh server — Ghostty",
                Some("com.mitchellh.ghostty"),
                Some("Ghostty"),
            ),
            "ghostty: ssh server"
        );
    }

    #[test]
    fn non_browser_titles_use_the_same_generic_prefix_rules() {
        assert_eq!(
            normalize_window_title("project - Zed", Some("dev.zed.Zed"), Some("Zed")),
            "zed: project"
        );
        assert_eq!(
            normalize_window_title("project - release notes", Some("dev.zed.Zed"), Some("Zed"),),
            "zed: project - release notes"
        );
    }

    #[test]
    fn normalized_titles_are_bounded_and_unicode_safe() {
        let normalized = normalize_window_title(&"å".repeat(80), None, None);
        assert_eq!(normalized.chars().count(), MAX_NORMALIZED_TITLE_CHARS);
        assert!(normalized.ends_with('…'));
    }
}

impl ManagedWindow {
    pub(crate) fn matches(&self, other: &ManagedWindow) -> bool {
        self.pid == other.pid
            && (self.frame.x - other.frame.x).abs() < 10.0
            && (self.frame.y - other.frame.y).abs() < 10.0
            && (self.frame.width - other.frame.width).abs() < 10.0
            && (self.frame.height - other.frame.height).abs() < 10.0
    }

    pub(crate) fn same_ax_window(&self, other: &ManagedWindow) -> bool {
        self.pid == other.pid && unsafe { ax_elements_equal(self.element, other.element) }
    }

    pub(crate) fn same_window(&self, other: &ManagedWindow) -> bool {
        if self.pid != other.pid {
            return false;
        }
        if matches!(
            (self.window_id, other.window_id),
            (Some(left), Some(right)) if left == right
        ) {
            return true;
        }

        self.same_ax_window(other)
    }

    pub(crate) fn key(&self) -> WindowKey {
        WindowKey {
            pid: self.pid,
            bundle_id: self.bundle_id.clone(),
            window_id: self.window_id,
            title: self.title.clone(),
        }
    }
}

#[cfg(test)]
mod window_identity_tests {
    use super::*;
    use std::mem::ManuallyDrop;

    fn window(window_id: u32, title: &str, element: AXUIElementRef) -> ManuallyDrop<ManagedWindow> {
        ManuallyDrop::new(ManagedWindow {
            pid: 42,
            bundle_id: Some("dev.zed.Zed".to_string()),
            window_id: Some(window_id),
            title: title.to_string(),
            frame: Frame::default(),
            element,
            manager_index: 0,
            decoration_only: false,
        })
    }

    #[test]
    fn native_window_key_identity_ignores_title_changes() {
        let before = window(10, "Old project — Zed", 1_usize as AXUIElementRef);
        let after = window(10, "New project — Zed", 2_usize as AXUIElementRef);

        assert_eq!(before.key(), after.key());
    }

    #[test]
    fn stable_ax_window_identity_survives_title_and_cg_id_changes() {
        let element = 1_usize as AXUIElementRef;
        let before = window(10, "Old project — Zed", element);
        let after = window(11, "New project — Zed", element);

        assert!(before.same_ax_window(&after));
        assert!(before.same_window(&after));
    }
}
