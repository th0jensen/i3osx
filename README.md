# i3osx

A native Rust macOS experiment that recreates the look and navigation feel of i3's `tabbed` layout.

- i3 default-style tab strip: focused border `#4c7899`, focused background `#285577`, unfocused background/border `#222222`.

- Click a tab to focus that window.
- Fullscreen AX windows are ignored, and overlays do not opt into fullscreen spaces.
- Multiple monitors are handled as isolated tabbed stacks, with one tab strip per monitor/space. Visible Space split trees are cached independently and restored before window reconciliation.
- The tab strip uses `NSScreen.visibleFrame` for normal layout and observes on-screen `SystemUIServer` menu-bar windows from mouse and workspace events, keeping the strip displaced until the auto-hidden menu bar is actually gone.
- Floating, non-standard, non-resizable, Finder, Terminal, System Settings, and utility/toast-style windows are ignored by layout and omitted from tabs.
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

## Window diagnostics

For windows that refuse to move or join a split, choose `i3` → `Dump Window Diagnostics` in the menu bar, then run `make logs`. The dump reports every currently managed window's PID, bundle ID, CGWindowID, AX identifier, title, frame, AX role/subrole, zero-based tab group/index, split membership, floating state, and focused state.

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
screensaver_timeout = 300
screensaver_command = "cmatrix"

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

Managed-window bottom padding is read from Spacebar's `position` and `height` commands in `~/.config/spacebar/spacebarrc`; no padding is reserved when Spacebar is positioned at the top. The embedded build also supports `cpu_temperature`, `network`, `disk`, and `load` boolean config commands; `power` controls the battery segment. The disk segment reports available space on the internal startup volume. Rule actions are `manage`, `ignore`, or `floating`. Last matching rule wins, so append overrides after the defaults.

### Independent screensaver

The optional screensaver is implemented entirely by i3osx and does not invoke or configure the native macOS screensaver or lock screen. Both settings live under `[general]`:

```toml
[general]
screensaver_timeout = 300
screensaver_command = "cmatrix"
```

`screensaver_timeout` is an integer number of inactive seconds. A timeout of `0` or an empty `screensaver_command` disables the feature. The command is passed as one script to `/bin/sh -lc`, so arguments, pipelines, redirections, executable paths, and scripts work:

```toml
screensaver_timeout = 600
screensaver_command = "/Users/thomas/bin/my-screensaver --quiet | sed 's/foo/bar/'"
```

The command runs once in a dedicated `/Applications/Ghostty.app` instance on the actual CoreGraphics primary display. That instance is launched as a normal borderless window with a unique forced title and environment session ID—never as native or non-native fullscreen—so activation does not create or animate to another Space. i3osx resizes it to the full physical display through Accessibility and gives only that exact window a sticky screensaver-level SkyLight tag. Other Ghostty processes and windows are not terminated or controlled.

Every secondary display is covered by an i3osx-owned opaque black panel at screensaver level. These panels join all Spaces, accept clicks so underlying applications are not exposed, and are keyed by display ID. Display connections, disconnections, resolution changes, and primary-display changes are reconciled while active; the command process is retained and moved when the primary display changes.

Before activation, genuine keyboard and mouse events reset the monotonic inactivity timer. While active, mouse movement and clicks continue without dismissal. The cursor hides immediately when the screensaver activates, reappears on movement, and hides again after two seconds without further movement. The first keyboard event dismisses the whole session and is consumed before Ghostty receives it. Natural command exit, Ghostty launch failure, unexpected window loss, app shutdown, and display-cover failure all use the same cleanup path.

Ghostty is required at `/Applications/Ghostty.app`. The installed i3osx binary requires both Accessibility and Input Monitoring permission. If the keyboard event tap cannot be created, the custom screensaver remains disabled rather than activating without reliable first-key suppression.

This user-space implementation can cover ordinary windows, i3osx chrome, normal Spaces, and native fullscreen Spaces, but macOS may still place security prompts, the login/lock window, emergency system UI, or other protected system-owned surfaces above third-party screensaver-level windows.

#### Manual screensaver QA

- Set `screensaver_timeout = 5` and `screensaver_command = "cmatrix"`; reload config and verify one command appears only on the primary display.
- Verify keyboard and mouse input reset the timer before activation.
- Verify a command with arguments and a pipeline launches through `/bin/sh -lc`.
- Press one key while active; verify dismissal, that the key does not reach the command, cursor restoration, and practical restoration of the previous app.
- Verify the cursor hides immediately on activation; move it on primary and secondary displays and verify it reappears without dismissal, then hides again after two seconds. Verify clicks do not dismiss or expose an underlying application.
- Use a naturally terminating command such as `screensaver_command = "sleep 2"`; verify complete cleanup and a fresh timeout.
- Temporarily move `/Applications/Ghostty.app` or use a machine without Ghostty; verify activation aborts without a hidden cursor or black orphan panels.
- Keep multiple ordinary Ghostty windows open; verify only the uniquely titled screensaver instance is terminated.
- Connect/disconnect displays, change the primary display, switch Spaces, and enter an application fullscreen Space while active.
- Generate keyboard input at the timeout boundary and repeat activation/dismissal cycles rapidly; verify no duplicate Ghostty instances or immediate reactivation.

## Required permission

Enable the built binary in:

`System Settings → Privacy & Security → Accessibility`

Then launch `i3osx` again.

Accessibility permission is required because macOS only allows window enumeration, raising, and focus control through the Accessibility API.

## Notes

macOS does not expose a public API for replacing the system window manager, so this app does not reparent client windows the way i3 does on X11. Instead, it tracks normal visible windows, draws an i3-compatible tab bar overlay on the focused window, and cycles focus with native APIs.
