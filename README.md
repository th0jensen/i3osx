# i3osx

A native Rust macOS experiment that recreates the look and navigation feel of i3's `tabbed` layout.

- i3 default-style tab strip: focused border `#4c7899`, focused background `#285577`, unfocused background/border `#222222`.

- Click a tab to focus that window.
- Fullscreen AX windows are ignored, and overlays do not opt into fullscreen spaces.
- Multiple monitors are handled as isolated tabbed stacks, with one tab strip per monitor/space.
- The tab strip uses `NSScreen.visibleFrame` for normal layout, checks on-screen `SystemUIServer` menu-bar windows via CoreGraphics, and only falls back to the tiny exposed top reveal strip above the dead-zone guard; leaving that strip restores the tab bar immediately.
- Floating, non-standard, non-resizable, Finder, System Settings, and utility/toast-style windows are ignored by layout and omitted from tabs.
- `Hyper` means `Ctrl + Opt + Cmd`.
- Keyboard bindings:
  - `Hyper-Left` focuses left.
  - `Hyper-Right` focuses right.
  - `Hyper-Shift-Left` moves within the active tab bar only: base tabs move among base/master tabs; split members move only inside the slave tab bar.
  - `Hyper-Shift-Right` moves within the active tab bar only: base tabs move among base/master tabs; split members move only inside the slave tab bar.
  - `Hyper-Enter` executes `~/scripts/toggle-ghostty.sh`.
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

## Required permission

Enable the built binary in:

`System Settings → Privacy & Security → Accessibility`

Then launch `i3osx` again.

Accessibility permission is required because macOS only allows window enumeration, raising, and focus control through the Accessibility API.

## Notes

macOS does not expose a public API for replacing the system window manager, so this app does not reparent client windows the way i3 does on X11. Instead, it tracks normal visible windows, draws an i3-compatible tab bar overlay on the focused window, and cycles focus with native APIs.
