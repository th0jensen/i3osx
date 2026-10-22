# i3osx

A native Rust macOS experiment that recreates the look and navigation feel of i3's `tabbed` layout.

- i3 default-style tab strip: focused border `#4c7899`, focused background `#285577`, unfocused background/border `#222222`.

- Click a tab to focus that window.
- Fullscreen AX windows are ignored, and overlays do not opt into fullscreen spaces.
- Multiple monitors are handled as isolated tabbed stacks, with one tab strip per monitor/space. Visible Space split trees are cached independently and restored before window reconciliation.
- The tab strip uses `NSScreen.visibleFrame` for normal layout and observes on-screen `SystemUIServer` menu-bar windows from mouse and workspace events, keeping the strip displaced until the auto-hidden menu bar is actually gone.
- `ignore` rules skip tiling and start eligible app windows as decorated floaters, including Finder, Terminal and System Settings. Floating windows stay outside screen-level tabs. Eligible distinct dialogs, sheets and utility windows receive border-only decorations; display-only indicators and native fullscreen remain excluded.
- Configurable window rules live at `~/Library/Application Support/i3osx/config.toml`; runtime state is persisted at `~/Library/Application Support/i3osx/state.json`.
- Spacebar is vendored and embedded directly in i3osx. It continues to read `~/.config/spacebar/spacebarrc`, always renders on all displays, and its bottom-positioned `height` automatically becomes the managed-window bottom padding. The vendored renderer adds i3status-style CPU temperature, local-IP network, battery, and load-average modules.
- Split/tab/floating state is saved and restored across restarts. If monitors disappear, split roots from missing displays are merged into the remaining active display instead of being discarded.
- A menu bar item (`i3`) provides `Restart`, `Stop`, `Open Config`, `Reload Config`, and a debugging-only window identity dump.
- `Hyper` means `Ctrl + Opt + Cmd`.
- Keyboard bindings:
  - `Hyper-Left` focuses left.
  - `Hyper-Right` focuses right.
  - `Hyper-Shift-Left` moves within the active tab bar only: base tabs move among base/master tabs; split members move only inside the slave tab bar.
  - `Hyper-Shift-Right` moves within the active tab bar only: base tabs move among base/master tabs; split members move only inside the slave tab bar.
  - `Hyper-Enter` executes `~/scripts/toggle-ghostty.sh` by default; override `general.ghostty_toggle_script` in the config.
  - `Hyper-F` toggles floating for the focused window.
  - `Hyper-V` starts vertical split mode; the next focused window enters to the right of the anchor. Focusing any member of an existing tree moves that complete tree while preserving its nested layout.
  - `Hyper-H` starts horizontal split mode; the next focused window enters below the anchor. Focusing any member of an existing tree moves that complete tree while preserving its nested layout.
  - `Hyper-T` toggles the pending split orientation.
  - `Hyper-Shift-T` turns off tab/split mode for the current monitor tree and returns its windows to normal managed tab mode.
- Active split trees collapse to one explicit master tab in the primary tab bar and render a full-width slave tab bar directly underneath only while focus is inside that split tree. Hidden split members retain their two-row geometry and receive no frame updates while the slave bar is absent. Tab titles use JetBrainsMono Nerd Font: an orientation-neutral hierarchy icon marks an existing tree, while leading horizontal or vertical split icons show pending intent. New splits are inserted relative to the active anchor, including nested windows and existing split subtrees. Focus traversal expands split trees inline: base tab → split member 1 → split member 2 → next base tab.
- Per-app `AXObserver` focus/window notifications trigger immediate refreshes, with mouse/key/workspace events and low-frequency polling only as fallback, so returning to a split tree is as snappy as public macOS APIs allow.
- Implemented in unsafe Rust using Cocoa/AppKit Objective-C bindings and native Accessibility APIs directly.

## Run

```sh
cargo run
```

## Install as a LaunchAgent

```sh
just install
```

This builds `target/release/i3osx`, waits for the existing LaunchAgent and processes to stop, stages and verifies the new executable, atomically replaces `~/Library/Application Support/i3osx/i3osx`, signs that stable installed path, rewrites `~/Library/LaunchAgents/com.th0jensen.i3osx.plist`, and starts it with `launchctl`. Installation fails if the old process remains alive or the relaunched PID is not executing the installed path. Project build artifacts are never cleaned, and `config.toml` plus `state.json` are preserved.

The LaunchAgent intentionally does **not** use `KeepAlive`: if Accessibility permission is missing, i3osx prompts once and exits instead of respawning in a permission-prompt loop.

The `justfile` uses the configured signing identity by default. Override it through the environment when needed:

```sh
SIGN_IDENTITY="Your Code Signing Identity" just install
```

Stopping before replacing the binary and signing the installed executable keeps macOS Accessibility/TCC identity much more stable across upgrades than running from `target/debug`/`target/release` directly.

Useful recipes:

```sh
just check
just restart
just stop
just status
just logs
just reset-accessibility
just uninstall
```

## Window diagnostics

For windows that refuse to move or join a split, choose `i3` → `Dump Window Diagnostics` in the menu bar, then run `just logs`. The dump reports every currently managed window's PID, bundle ID, CGWindowID, AX identifier, title, frame, AX role/subrole, zero-based tab group/index, split membership, floating state, and focused state.

If macOS gets stuck repeatedly asking for Accessibility permission after an unsigned upgrade, reset Accessibility and reinstall:

```sh
just reset-accessibility
just install
```

Grant Accessibility to the installed `i3osx` entry once. Future upgrades should use `just install` so the same installed path and signing identity are reused.

## Config

On first launch, i3osx writes a default config to:

```text
~/Library/Application Support/i3osx/config.toml
```

Example rule format:

```toml
[general]
ghostty_toggle_script = "/Users/thomas/scripts/toggle-ghostty.sh"

[[rules]]
action = "ignore"
bundle_id = "com.apple.finder"

[[rules]]
action = "floating"
title_contains = "Preferences"

[[rules]]
action = "manage"
bundle_id = "dev.zed.Zed"
```

Managed-window bottom padding is read from Spacebar's `position` and `height` commands in `~/.config/spacebar/spacebarrc`; no padding is reserved when Spacebar is positioned at the top. The embedded build also supports `cpu_temperature`, `network`, `disk`, and `load` boolean config commands; `power` controls the battery segment. The disk segment reports available space on the internal startup volume. Rule actions are `manage`, `ignore`, or `floating`; `ignore` and `floating` both leave eligible owners floating with decorations. Exclude decorations separately with a `decoration_rules` entry using `enabled = false`. Last matching rule wins, so append overrides after the defaults.


## Required permission

Enable the built binary in:

`System Settings → Privacy & Security → Accessibility`

Then launch `i3osx` again.

Accessibility permission is required because macOS only allows window enumeration, raising, and focus control through the Accessibility API.

## Window decorations

Floating windows get an external i3 title strip and focus border; native titlebars, toolbars and controls remain intact (Design B). Eligible auxiliary clients get a border without an extra title. `Hyper-G` joins ordinary floating windows into a tab group and `Hyper-Shift-G` detaches the focused member. Drag the active floating title to move, or right-drag to resize.

Decoration options, the global square-client-corner opt-in and manual QA steps are documented in [Window decorations and QA](docs/window-decorations-qa.md). The [implementation review](docs/retromac-i3-window-decorations-review.html) records request-to-evidence comparisons and outstanding issues. `just smoke` checks the installed identity, AX discovery, offscreen title drawing and preference journal without operating user windows.

## Platform limits

macOS does not expose a public API for replacing the system window manager, so this app does not reparent client windows the way i3 does on X11. Instead, it tracks normal visible windows, draws an i3-compatible tab bar overlay on the focused window, and cycles focus with native APIs.
