# i3osx

A native Rust macOS experiment that recreates the look and navigation feel of i3's `tabbed` layout.

- i3 default-style tab strip: focused border `#4c7899`, focused background `#285577`, unfocused background/border `#222222`.

- Click a tab to focus that window.
- Fullscreen AX windows are ignored, and overlays do not opt into fullscreen spaces.
- Multiple monitors are handled as isolated tabbed stacks, with one tab strip per monitor/space.
- The tab strip uses `NSScreen.visibleFrame` for normal layout, checks on-screen `SystemUIServer` menu-bar windows via CoreGraphics, and only falls back to the tiny exposed top reveal strip above the dead-zone guard; leaving that strip restores the tab bar immediately.
- Floating, non-standard, non-resizable, Finder, System Settings, and utility/toast-style windows are ignored by layout and omitted from tabs.
- Configurable window rules live at `~/Library/Application Support/i3osx/config.toml`; runtime state is persisted at `~/Library/Application Support/i3osx/state.json`.
- Split/tab/floating state is saved and restored across restarts. If monitors disappear, split roots from missing displays are merged into the remaining active display instead of being discarded.
- A menu bar item (`i3`) provides `Restart`, `Stop`, `Open Config`, and `Reload Config`.
- `Hyper` means `Ctrl + Opt + Cmd`.
- Keyboard bindings:
  - `Hyper-Left` focuses left.
  - `Hyper-Right` focuses right.
  - `Hyper-Shift-Left` moves within the active tab bar only: base tabs move among base/master tabs; split members move only inside the slave tab bar.
  - `Hyper-Shift-Right` moves within the active tab bar only: base tabs move among base/master tabs; split members move only inside the slave tab bar.
  - `Hyper-Enter` executes `~/scripts/toggle-ghostty.sh` by default; override `general.ghostty_toggle_script` in the config.
  - `Hyper-F` toggles floating for the focused window.
  - `Hyper-V` starts vertical split mode; the anchor tab shows a `↔` hint and the next focused window enters the current tree to the right of the anchor.
  - `Hyper-H` starts horizontal split mode; the anchor tab shows a `↕` hint and the next focused window enters the current tree below the anchor.
  - `Hyper-T` toggles the pending split orientation.
  - `Hyper-Shift-T` turns off tab/split mode for the current monitor tree and returns its windows to normal managed tab mode.
- Active split trees collapse to one explicit master tab in the primary tab bar (`▣ Split: ...`) and render a full-width slave tab bar directly underneath only while focus is inside that split tree. Focus traversal expands split trees inline: base tab → split member 1 → split member 2 → next base tab.
- Per-app `AXObserver` focus/window notifications trigger immediate refreshes, with mouse/key/workspace events and low-frequency polling only as fallback, so returning to a split tree is as snappy as public macOS APIs allow.
- Implemented in unsafe Rust using Cocoa/AppKit Objective-C bindings and native Accessibility APIs directly.

## Run

```sh
cargo run
```

## Install as a LaunchAgent

```sh
make install
```

This builds `target/release/i3osx`, stops the existing LaunchAgent, installs the binary to `~/Library/Application Support/i3osx/i3osx`, signs that stable installed path, writes `~/Library/LaunchAgents/com.th0jensen.i3osx.plist`, and starts it with `launchctl`.

The LaunchAgent intentionally does **not** use `KeepAlive`: if Accessibility permission is missing, i3osx prompts once and exits instead of respawning in a permission-prompt loop.

By default the Makefile uses ad-hoc signing. For the most stable TCC identity across rebuilds, sign with a persistent local or Developer ID code-signing identity:

```sh
make install SIGN_IDENTITY="Your Code Signing Identity"
```

Stopping before replacing the binary and signing the installed executable keeps macOS Accessibility/TCC identity much more stable across upgrades than running from `target/debug`/`target/release` directly.

Useful Make targets:

```sh
make restart
make stop
make status
make logs
make reset-accessibility
make uninstall
```

If macOS gets stuck repeatedly asking for Accessibility permission after an unsigned upgrade, reset Accessibility and reinstall:

```sh
make reset-accessibility
make install
```

Grant Accessibility to the installed `i3osx` entry once. Future upgrades should use `make install` so the same installed path and signing identity are reused.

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

Rule actions are `manage`, `ignore`, or `floating`. Last matching rule wins, so append overrides after the defaults.

## Required permission

Enable the built binary in:

`System Settings → Privacy & Security → Accessibility`

Then launch `i3osx` again.

Accessibility permission is required because macOS only allows window enumeration, raising, and focus control through the Accessibility API.

## Notes

macOS does not expose a public API for replacing the system window manager, so this app does not reparent client windows the way i3 does on X11. Instead, it tracks normal visible windows, draws an i3-compatible tab bar overlay on the focused window, and cycles focus with native APIs.
