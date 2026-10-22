# Window decorations: implementation and QA

Branch: `feature/i3-window-decorations`.

The implementation targets design C in the [RetroMac investigation](retromac-i3-window-decorations.html): a square i3 frame with the native heading replaced where the window exposes a separate, measurable titlebar. This does not reparent another application's content. Native unified toolbars stay usable, and an external title strip is the fallback. Only floating owners receive companion frames and titles; tiled windows keep the existing screen-level tab rows without a blue client outline. macOS window shadows remain native.

Floating owners now stay in a separate inventory and receive focus, geometry, title, and lifecycle observations without entering tiled placement. `ignore` means ignore for tiling: eligible ignored app windows start as floaters and retain decorations. Movable non-resizable standard windows can float too. Borders are mouse-transparent and ordered relative to their owner at normal window level. Their own shadows are disabled. One-window CoreGraphics metadata queries and event notifications drive movement without full window-list scans or AX frame requests. AX remains the fallback and a 0.5-second passive reconciliation checks visibility at idle. Rendering changes only dirty geometry/style/title state. No capture permission is required.

Pure translation bypasses AppKit: `companion_motion.rs` keeps only our own panel IDs and owner-relative offsets in a synchronized registry. A dedicated user-interactive worker samples fresh single-window server metadata up to 120 Hz while a mouse button is held; movement notifications wake the same single writer. It operates independently of the main run loop, so delayed notifications cannot overwrite a newer sample. Both companion positions and their owner-relative stacking are submitted together in one WindowServer transaction. Ordering is reasserted throughout the gesture, including stationary samples, to handle a native owner being raised after its move. Idle polling checks button state without querying geometry unless notified. This extends [RetroMac's direct server movement](https://github.com/klotzbrocken/RetroMac/blob/182f3ffed69133638cf0f4654c52a70aba8353e6/Sources/SkyLightBridge/SkyLightBridge.c#L140) to a pair of AppKit-created companion surfaces. No foreign window is written by this renderer. Registry removal serializes with in-flight movement before panel destruction; a registration revision rejects samples captured before a panel replacement.

Resizing and unavailable/contended native tracking fall back to AppKit on main, with implicit layer actions disabled and border/title movement batched. On returning to AppKit, its cached origins are seeded with the last direct server position before applying the target. This also handles a window returning to its original position, where a stale AppKit cache could otherwise suppress the needed write. The common-mode 120 Hz poll remains a fallback. These changes shorten the read-to-presentation path; they do not attach foreign content into one window or establish zero visible separation.

The cross-process [probe source](evidence/rapid-motion-probe.m) and [REA observation](evidence/rapid-motion-probe.json) record why foreign movement-group attachment was not adopted. The API either accepted without carrying a normal AppKit move or returned `1001` under the debugger. Relative-origin experiments were also ineffective. A direct transaction moving only the probe's own panel reached the requested server position with zero position error. These are observations of owned, offscreen test windows on this host, not proof of every application's drag behavior. The shipped smoke probe additionally checks the exact Rust transaction path from a worker thread and the AppKit handoff.

Dragging a floating title moves its native owner; right-dragging the title resizes it. Geometry writes are serialized on a user-interactive QoS worker and coalesced per owner. The worker uses live WindowServer bounds instead of redundant AX position/size reads before writing, with AX fallback if those bounds are unavailable. Each completed write schedules an owner-specific companion update. Focus/title-triggered AX discovery waits until mouse release, including the interval before the first drag event. Clicks select group members by retained window identity, not the tiled-window array index. User apps can constrain geometry; rendering follows their actual on-screen frames.

## Configuration

Existing configuration files continue working. These are the available settings:

```toml
[decorations]
enabled = true
floating_titlebar = true
title_height_points = 22.0
border_width_points = 2.0
border_overlap_points = 0.0
titlebar_mode = "auto" # auto, external, replace
corner_mode = "native" # or square_experimental
corner_radius_points = 0.25

[[decoration_rules]]
bundle_id = "com.example.App"
titlebar_mode = "external"

[[decoration_rules]]
bundle_id = "com.example.MeasuredApp"
titlebar_mode = "replace"
native_titlebar_height = 28.0

[[decoration_rules]]
bundle_id = "com.example.UnsuitableApp"
enabled = false
```

Rules match exact bundle ID and optional raw, case-sensitive `title_contains`. Matching fields override earlier matching fields. Decoration rules do not change layout membership. Global `enabled = false` wins over all decoration rules. Native height overrides must be measured; they cover the specified top area, including native controls. Without an override, `replace` uses the same conservative proof as `auto`: close-button geometry, validation of any exposed title element, and content below the proposed title region. Only the actual native window controls are excluded from that content check. Unknown, oversized or overlapping content trees fall back to an external strip.

`square_experimental` sets the undocumented global `NSConvolutionOverride1` preference to `corner_radius_points`, default `0.25`. User QA found `0.5` effective with a visible gap and `0.01` too small to work. The intermediate `0.25` is the next experiment, not a verified minimum. Zero means no override, and small positive values may also be ineffective on some app/OS paths. The default border overlap is now zero: all two points of the outline sit outside the client edge, avoiding the previous half-point intrusion. A positive `border_overlap_points` remains an optional seam adjustment. The preference affects apps as they reopen; i3osx does not restart Finder, Dock or any user app. Running apps may retain rounded corners. Applications with custom chrome or hosted video may behave differently. Decoration exclusions do not scope this global preference.

A single native AppKit tab contained entirely within a proven title area can be represented by the i3 heading. Two or more native tabs retain their native controls and use the external fallback. Replacement retains the measured native title height; this feature cannot reclaim space reserved by the application's own chrome. `i3osx --inspect-titlebars` prints geometry and tab counts, without document titles or contents, for diagnosing app-specific rules.

The original preference's XML property-list bytes, including type and absence, are journaled before the write. A process lock prevents competing i3osx owners. Stop, normal exit and SIGTERM restore it. Crash recovery runs on next launch. An external conflicting edit is retained, with the journal left in place for inspection instead of overwriting that edit. The journal is `~/Library/Application Support/i3osx/corner-preference-journal.json`.

Use the menu's **Reload Config** or `Hyper-R` after editing. To return to native appearance, set `decorations.enabled = false` and `corner_mode = "native"`, then reload. Already-created app windows may need their app reopened to pick up restored corners.

## Floating tab groups

1. Float at least two eligible windows with `Hyper-F`, or use floating rules.
2. Focus one floater, then another on the same display. Press `Hyper-G` to join the current window to the previously focused floater (or the first other floater on that display).
3. Click tabs to select the owner. Drag the active tab to move the group; right-drag it to resize. Selecting another tab is a click; drag it on a subsequent press.
4. Press `Hyper-Shift-G` to detach the focused member. Returning a manually floated window to tiling also detaches it.

Groups persist member identities in `state.json`. Members share the active owner's accepted frame. They remain distinct macOS windows in Mission Control and app/window switching; this is a companion-based approximation of an i3 floating container. Apps can impose different minimum sizes. Only currently eligible members on the current Space are reconciled; off-Space owners are not moved by a group update. Ignored apps can join groups as floaters; fullscreen, modal sheets and non-standard utility windows remain excluded.

## Deployment and smoke checks

```sh
just check
just render-smoke
just install
just smoke
just status
just logs
```

`just smoke` verifies the installed signature and running executable path, parses the actual config, checks Accessibility, enumerates eligible owners and displays, renders the real title view to an offscreen bitmap, exercises 32 move/resize steps on its own hidden companion panels, and verifies the corner preference against its journal. A second probe moves two clear panels through 64 reversals from a worker thread and checks both server positions within half a point. It also checks returning to AppKit control at the original cached position. Their content views are hidden, backgrounds clear, shadows disabled and input ignored. Off-display movement proved unreliable in the prior probe on this host, so the test now uses invisible surfaces inside the display. Another 16 moves repeatedly raise a probe-owned owner while its main run loop is blocked; only the independent production tracker may follow and restore both companions above it. These three empty, clear panels also have no visible pixels or input. Only the on-screen CoreGraphics list guarantees front-to-back order. Initial AppKit backing/ordering is allowed to settle before testing. Position checks have a 250 ms deadline: they establish correctness, not a visual latency target. All probes run in `just render-smoke` and the signed installation preflight too.

No user application is clicked, focused, dragged, resized, minimized or restarted by these probes. They do not capture screenshots. The probes verify server geometry, handoff and ordering of their own panels; they do not measure end-to-end visual drag latency or establish behavior for foreign applications under load.

The deployment backup directory and observed smoke results are recorded in `deployment-smoke.txt`. No screenshots or user document content are captured by the smoke check. The original HTML investigation remains a source analysis pinned to the original repository revisions; this document describes the later implementation.

The signed native probes showed execution-context sensitivity on this host: launching from Application Support could leave direct positions unchanged, while a byte-identical temporary copy passed. The recipes now verify and run isolated signed copies; they separately verify the actual installed service's path, signature and survival. The cause remains unresolved. Treat the probes as scoped evidence, and use real native dragging under load to accept the running service's visual result.

## Manual QA while using the Mac

Please check these in your normal workflow:

- Float/unfloat a window; ensure it keeps its title and outline while floating and returns cleanly to the screen tabs.
- Activate another application over it: the buried window's title and border must stay behind that application. Check partially overlapping windows too.
- Move and resize through the native controls and the i3 title. Verify toolbar buttons, tabs and content clicks remain usable. Use the external-mode rule if an app's title region is unsuitable.
- Repeat native title/window dragging under normal workload and load, separately from dragging the painted i3 title. The latest user QA found the managed path mostly stable but native dragging still jiggled under load and raised the owner above its frame. The independent tracker and transactional reordering address those paths; visual acceptance of this revision is pending.
- Minimize, restore, close, hide and quit. Look for orphan surfaces or a title left above an animation.
- Join two floaters, switch their tabs, drag/resize the active member, detach, and restart i3osx to check saved membership.
- Switch Spaces, use native fullscreen and Mission Control, and return. Try different scale displays or unplug a display if that is part of your workflow.
- Reopen an app to evaluate real square corners. Check browsers, custom chrome and video calls independently; do not assume an outline proves the underlying client is square.
- Check that Stop restores the preference, and use Restart to resume. The menu's Dump Window Diagnostics includes floating owners and decoration identities/frames for bug reports.

Remaining platform limits: foreign native chrome is covered rather than removed from its app, native client clipping depends on the app/OS preference, shadows are retained, tab groups do not become one system window, and stacking/Spaces/drag smoothness still require your visual QA on the live desktop.
