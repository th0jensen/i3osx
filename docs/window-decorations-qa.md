# Window decorations: Design B and QA

Branch: `feature/i3-window-decorations`. Current runtime: `6944e10`.

The Mission Control entry fade/follow experiment was rejected in live user QA and reverted. Decorations hide immediately and tracking pauses during the overview again. The P1 drag-tracking revision, Design B native controls, cursor filter and square-client-corner option remain intact.

The current direction is fully Design B: an external i3 title and square outline around native client chrome. Native headings, toolbars and controls remain. You separately authorized square client corners; the new opt-in now requests radius 0.5 globally after apps reopen. Design C title coverage remains removed. Its old corner-mode/radius keys are retired; the new corner-only boolean is independent of title styling. Existing config files still load, but `titlebar_mode`, `native_titlebar_height`, `corner_mode` and `corner_radius_points` are retired and ignored. They cannot enable native coverage or a corner override.

## Stacking

Both active and inactive border/title companions use the exact owner WindowServer level. Active companions use owner sublevel + 1 (saturating at the integer limit), keeping them above repeated native drag raises without a higher window level. Inactive companions return to the owner’s exact sublevel and relative order. Active chrome no longer uses level 501. The top tab row is level 4 and its input guard level 5, down from 502/503. The status bar stays at 502 as requested. Mission Control still hides floating decorations and screen tab panels, pauses geometry sampling and restores retained state on exit. Real Cmd-Tab and overview animation acceptance remains user-led.

## Ordinary floating windows and clients

Ordinary floaters get a 22-point external heading and a 2-point square outline by default. The outline is input-transparent. Ignored eligible apps start floating and retain decorations. Tiled windows retain the screen tab rows and have no blue client outline.

Interactive dialogs, alerts, sheets and utility windows are accepted as border-only clients. Actual native close/default/cancel elements qualify a window; otherwise actionable content or ordinary title/movement must also have writable AXMain/AXFocused or modal status; ordinary movable titled windows remain eligible. A floating indicator’s title or nominal movement alone does not qualify it. The system cursor-accessory service is excluded. Nonactivating cursor accessories with buttons should remain undecorated; window size alone is not the filter. Standard windows that cannot be tiled, and non-document preferences windows in document apps, also enter the floating decoration inventory instead of being discarded. They receive no extra title strip, do not join floating groups and are not clamped or repositioned automatically. Their app retains modal behavior and placement. Per-app decoration exclusions still apply.

Discovery examines `AXWindows` and attached `AXSheets` / direct window children, bounded to four levels and 256 candidates. A candidate needs a distinct visible CG window at an application level (0–19), with native identity or a matching frame. Shared parent IDs are deduplicated; an embedded alert without its own surface is not independently framed. Menus, tooltips, popovers, minimized/fullscreen windows and system overview surfaces are excluded. Actual per-app alert/preferences/sheet coverage remains manual QA.

## Movement, focus and culling

Native movement notifications sample direct WindowServer bounds/level geometry inline, bypassing public snapshot construction unless optional direct reads fail. A mutex serializes the complete read/write with a user-interactive fallback worker, preventing old samples from rewinding newer ones. The active owner uses a 1 ms server-only sampling budget during input, with idle order checks every 100 ms. Managed AX pointer targets remain independently capped at 240 Hz. Stationary stacking repair is limited to about 8 ms; movement, strata changes and order events still repair immediately. Focus/title-only repaints retain motion registration and do not reconcile stale AppKit origins. Successful inline samples no longer wake a redundant immediate sample. Both companion positions and the current owner-relative level/sublevel/order commit together; only our own surfaces are moved. AppKit handles drawing, resizing, lifecycle and cached-origin reconciliation at handoff.

Focus reconciliation first resolves the actual focused control’s containing window, with app focused/main-window fallback, then matches it to the discovered native identity. Focused-control notifications update cached chrome without full discovery. This lets Settings/About-style auxiliary borders follow real focus even if the app’s focused-window attribute still names a document. Mouse-down immediately repaints cached border/title focus. Pointer ownership drives tracking and appearance through dragging; release retains it until fresh native focus is read. Cached pre-drag focus cannot immediately revive the previous window, and background-app AX focus events are ignored. This does not send native focus commands for content clicks or add AX discovery to the motion path.

Managed-title dragging uses a gesture writer that samples the current pointer independently of queued main-thread mouse events, up to 240 Hz. Accessibility animation suppression is acquired once per gesture and restored on release, cancellation, replacement, overview entry or normal writer-scope exit. The writer follows fresh server geometry after AX writes, without a main-thread completion hop. It never positions chrome ahead of the owner’s accepted frame. AX writes already in progress cannot be interrupted; application response and separate server presentation can still cause visible differences.

Workspace deactivation clears the pointer/native presentation handoff and repaints cached chrome immediately on event delivery, before AX discovery. Current-app activation reads only its focused window for cached feedback. Full focus-driven reconciliation waits until the last switch has been quiet for 100 ms; the style change itself has no deliberate delay. Stale app reads and background focus events cannot reactivate a departed owner. This reduces work during rapid Cmd-Tab, but is not a real-time guarantee under main-thread stalls.

Inactive owners stop geometry/stack sampling after a main-thread owner-relative reconciliation. Their title, style, visibility and lifecycle monitoring remain. Activation resynchronizes geometry. Overview entry hides registered surfaces through the server, cancels pending managed geometry and blocks recreation until exit. No GPU reduction or visual latency value was measured.

## Tiled browser versus floating Settings focus

The selected tiled window is retained for layout and keyboard navigation even while a floating client is focused. That selection no longer implies active tab styling. Both top tabs and floating borders now use the same presentation owner: the pointer target during interaction/release handoff, otherwise the actual native focus. Focusing Browser Settings dims the remembered browser tab; returning to the browser restores it. Pointer-down and auxiliary focus callbacks repaint cached tab state without floating-geometry reconciliation or full discovery. A regression covers remembered browser selection while Settings has focus, and the existing handoff test also checks presentation-owner identity.

## Configuration

```toml
[decorations]
enabled = true
floating_titlebar = true
title_height_points = 22.0
border_width_points = 2.0
border_overlap_points = 0.0
square_client_corners = true # defaults false; explicitly enabled here

[[decoration_rules]]
bundle_id = "com.example.App"
enabled = false
```

Rules match exact bundle ID and optional raw, case-sensitive `title_contains`. Later matching fields override earlier ones; global `enabled = false` wins. Decoration rules do not change tiling membership. Reload through the menu or `Hyper-R`.

The separate `square_client_corners` boolean defaults false. You explicitly enabled it on this Mac after the Design B rollback. It applies global `NSConvolutionOverride1 = 0.5`, independently of native title-bar coverage. Existing apps may keep cached masks until fully quit and reopened. No app was restarted automatically. The ownership journal preserves the exact original type/value/absence before writing and restores only if the current value still matches the owned write. Disabling the option and reloading, or stopping management, restores the original value unless an external edit conflicts. Per-app exclusions do not scope this global preference. Current smoke verifies the radius and journal, not actual Browser rendering.

## Floating groups

Float two ordinary windows with `Hyper-F` or rules. Focus one, then the other, and press `Hyper-G` to join. Click a tab to select; drag the selected title to move or right-drag to resize. `Hyper-Shift-G` detaches the focused member. Groups persist member identities but remain distinct macOS windows. Border-only client windows cannot join or be manually converted into tiled clients.

## Deployment and smoke

```sh
just check
just render-smoke
just install
just smoke
just status
```

124 tests, formatting and both builds pass. Signed preflight and installed smoke pass. Probes check hidden title drawing and nine focus-color phases across an ordinary window and a border-only dialog, including gaining and losing active state without adding a title, 32 hidden move/resize steps, 64 paired direct moves and AppKit handoff, eight stale-origin focus/title repaints without losing registration or moving server surfaces, and 16 main-blocked inline/idle owner-relative hierarchy cases. A simulated system surface at 101 must cover both companions and top tabs; the status probe stays 502. Inactive relative-order reconciliation allows AppKit presentation to settle. Culling and isolated overview hide/pause/restore pass.

Only the probes’ own invisible windows are manipulated. No user app is clicked, focused, moved, resized or restarted; no real Mission Control or app switcher is invoked. The temporary signed diagnostic copies verify geometry correctness, not end-to-end foreign-window dragging. Their execution-context sensitivity remains unresolved and recorded in `deployment-smoke.txt`.

Latest inventory: one display, one tiled window, three floaters, no border-only client visible. Earlier read-only metadata identified Browser Settings as a separate client. The small-window sample did not capture the cursor Caps Lock surface. Browser and System Settings both have native close elements and writable AXMain, while AXFocused is read-only on those windows. The latest priority is the minor native-chrome gap. The deployed follow-up removes snapshot reads and shortens the native sampling interval; its visual acceptance remains open. The Ghostty Caps Lock filter still needs a live check. The new eligibility filter is deployed for another visual pass. You identified Ghostty as the host of the cursor Caps Lock popup. The separate square client-corner preference is now enabled globally at 0.5, with original absence journaled. You confirmed the corners are now square; other running apps may still need reopening to adopt the preference. No app restart or logout was automated. Live drag and focus-switching acceptance remains user-led. See [current evidence](evidence/design-b-client-windows.json), [deployment history](deployment-smoke.txt) and [HTML review](retromac-i3-window-decorations-review.html).

## Manual acceptance

- Rapidly repeat Cmd-Tab with focused floaters; check each previous border dims at focus loss without lingering or flashing, and verify no border/title clips it. Enter/exit Mission Control and check top tabs hide and restore. Status placement should be unchanged.
- Trigger Caps Lock or another display-only indicator and confirm it has no border. Focus/unfocus Settings or About and check active/inactive colors. Open an alert, modal, preferences window and attached sheet in normal apps. Check one border per distinct surface, no extra heading, no forced movement, correct stacking and clean dismissal.
- Switch between the tiled browser and its floating Settings window: only the actually focused chrome should be active. Fully quit and reopen Browser when convenient, then check the client corners as well as the square external frame. Native title bars and controls should remain intact. Drag the client and confirm its border stays above it. Click an inactive window and immediately drag; check immediate focus color, no previous-window flash at release and alignment under workload. Compare native dragging with the managed title at high speed under load, including abrupt reversals, release and right-drag resizing.
- Check float/unfloat, groups, minimize/restore, hide/quit, Spaces/fullscreen and different displays. Confirm corner behavior in further apps when convenient; square corners have been user-confirmed on this pass.

`i3osx --inspect-client-windows` provides read-only role, identity, focus, size and eligibility metadata for the current inventory. It prints no window titles or document content and changes no native focus. It is diagnostic evidence, not visual QA.

P1 read-path evidence: installed read-only sample (32 each) measured direct bounds/level median 87.3 μs, p95 101.8 μs versus public snapshots median 462.2 μs, p95 505.7 μs. Owned-panel timing separately observed a 17.5 ms snapshot outlier. These API durations are not visual drag latency. Position and level probes continue to use public snapshots as an independent oracle. See [timing evidence](evidence/native-gap-read-paths.json).
