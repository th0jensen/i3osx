# Window decorations: implementation and QA

Branch: `feature/i3-window-decorations`.

The implementation targets design C in the [RetroMac investigation](retromac-i3-window-decorations.html): a square i3 frame with the native heading replaced where the window exposes a separate, measurable titlebar. This does not reparent another application's content. Native unified toolbars stay usable, and an external title strip is the fallback. Only floating owners receive companion frames and titles; tiled windows keep the existing screen-level tab rows without a blue client outline. macOS window shadows remain native.

Floating owners now stay in a separate inventory and receive focus, geometry, title, and lifecycle observations without entering tiled placement. `ignore` means ignore for tiling: eligible ignored app windows start as floaters and retain decorations. Movable non-resizable standard windows can float too. Borders are mouse-transparent. Per the latest layering request, the focused/interacted owner’s borders and floating titles use level 501, above macOS application and drag windows (dragging level 500). The i3 status and screen tab bars use 502; tab input guards use 503. Active chrome stays above other applications. On deactivation, companions instead match their owner’s level/sublevel and sit directly above it, allowing higher windows to cover them. This one-time transition is cached across inactive title redraws; hiding or destroying panels invalidates it. System presentation above these bands is not overridden. Their own shadows are disabled. One-window CoreGraphics metadata queries and event notifications drive movement without full window-list scans or AX frame requests. AX remains the fallback and a 0.5-second passive reconciliation checks visibility at idle. Rendering changes only dirty geometry/style/title state. No capture permission is required.

Pure translation bypasses AppKit: `companion_motion.rs` keeps only our panel IDs and relative offsets. Native move notifications sample fresh server geometry and update companions inline, removing the worker scheduling hop. A mutex serializes the entire read/write operation with a user-interactive fallback worker so an older sample cannot rewind a newer one. The worker samples only the focused/interacted owner up to 120 Hz during a gesture and checks its idle stack every 100 ms. Inactive owners are excluded. Both positions and the fixed chrome band commit together. This extends [RetroMac's direct server movement](https://github.com/klotzbrocken/RetroMac/blob/182f3ffed69133638cf0f4654c52a70aba8353e6/Sources/SkyLightBridge/SkyLightBridge.c#L140). A prior sublevel-promotion probe reproduced incorrect stacking with correct positions; owner-strata matching was implemented in f1d0ba8, then superseded by your explicit global-layer request. No hard-coded Mach message IDs are shipped. The renderer writes only its own companion IDs. Registry removal serializes with movement; revisions reject samples captured before replacement.

Resizing and unavailable native tracking fall back to AppKit on main, with implicit layer actions disabled and border/title movement batched. On returning to AppKit, its cached origins are seeded with the last direct server position before applying the target. This also handles a window returning to its original position, where a stale AppKit cache could otherwise suppress the needed write. The common-mode 120 Hz poll remains a fallback. These changes shorten the read-to-presentation path; they do not attach foreign content into one window or establish zero visible separation. Contended callbacks defer rather than applying stale geometry.

The cross-process [probe source](evidence/rapid-motion-probe.m) and [REA observation](evidence/rapid-motion-probe.json) record why foreign movement-group attachment was not adopted. The API either accepted without carrying a normal AppKit move or returned `1001` under the debugger. Relative-origin experiments were also ineffective. A direct transaction moving only the probe's own panel reached the requested server position with zero position error. These are observations of owned, offscreen test windows on this host, not proof of every application's drag behavior. The shipped smoke probe additionally checks the exact Rust transaction path from a worker thread and the AppKit handoff.

Dragging a floating title moves its native owner; right-dragging the title resizes it. Geometry writes are serialized on a user-interactive QoS worker and coalesced per owner. The worker uses live WindowServer bounds instead of redundant AX position/size reads before writing, with AX fallback if those bounds are unavailable. Each completed write schedules an owner-specific companion update. Focus/title-triggered AX discovery waits until mouse release, including the interval before the first drag event. Clicks select group members by retained window identity, not the tiled-window array index. User apps can constrain geometry; rendering follows their actual on-screen frames.

## Inactive culling and Mission Control

Unfocused floating decorations retain their last rendered geometry. A one-time main-thread transition reconciles AppKit levels, commits the owner’s strata and restores relative panel order directly above the native owner. Their title text and focus styling can update, but the decoration worker then stops sampling, moving or reordering them. Background geometry callbacks are ignored for decoration tracking. Focus or pointer interaction selects one owner and resynchronizes it; a pointer gesture retains ownership until release even if delayed focus notifications arrive. Inactive groups do not repeatedly read their active member's frame or push geometry to members. Ordinary window discovery, visibility, title and destruction monitoring remain enabled. This culls decoration work; it does not suspend the entire window manager. A window moved/resized by its app while inactive resynchronizes its frame on activation.

Mission Control, App Exposé and Show Desktop hide our decoration windows and tiled tab panels while retaining state. WindowServer event 1204 supplies early entry; Dock AX overview/exit notifications run in common modes. The fast path orders our registered surfaces out and blocks worker sampling before main-loop cleanup; the main path hides AppKit panels and cancels pending decoration moves. Refresh and callback paths cannot recreate visible decorations while suppressed. Exit reconciles current windows and restores eligible presentation. A Dock scene fallback handles early events and startup inside overview. This adapts [yabai's overview observation](https://github.com/asmvik/yabai/blob/master/src/mission_control.c) and [fallback scene check](https://github.com/asmvik/yabai/blob/master/src/event_loop.c#L1331-L1380). No real Mission Control interaction was automated.

The strengthened smoke checks 16 transitions through owner levels 0, 3, 8 and 500, with sublevels 0/17 and stationary raises, while main is blocked. Eight exercise the inline native-notification path; eight use idle fallback sampling without movement callbacks. A second simulated client stays at drag level 500. Both companions must remain at 501, above both clients and below two simulated i3 bars at 502. Deactivation must restore the owner’s exact strata, above its owner and below another covering client, then inactive sampling must stop and resume. Unlike the sixteen drag/idle cases, this resting transition allows AppKit presentation to settle on main. An isolated presentation-state toggle checks hide, pause and restoration without opening the user's Mission Control. The installed service registered all four Dock AX notifications. Real focus/content interaction, overview transitions and GPU usage remain user QA; no GPU reduction was measured. See [retained regression evidence](evidence/stacking-regression.json).

## Pointer focus during native dragging

Clicking a native window immediately gives its existing border and title focused styling from cached surfaces. Pointer ownership drives both tracking and appearance throughout the gesture, even when native focus notifications arrive late. Release retains that presentation until a fresh native-focus read; cached pre-drag focus cannot briefly recolor or elevate the previous window. Background-app AX focus notifications are ignored. Mouse-up schedules reconciliation even for an ordinary click. This does not issue a native focus command for content clicks or add AX discovery to the drag path. The regression test covers stale focus through release, and the hidden renderer checks actual border RGB and title focus state through four phases. Real click-and-immediate-drag acceptance remains user QA.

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

`just smoke` verifies the installed signature and running executable path, parses the actual config, checks Accessibility, enumerates eligible owners and displays, renders the real title view to an offscreen bitmap, exercises 32 move/resize steps on its own hidden companion panels, and verifies the corner preference against its journal. A second probe moves two clear panels through 64 reversals from a worker thread and checks both server positions within half a point. It also checks returning to AppKit control at the original cached position. Their content views are hidden, backgrounds clear, shadows disabled and input ignored. Off-display movement proved unreliable in the prior probe on this host, so the test now uses invisible surfaces inside the display. Another 16 transitions move or raise a probe-owned owner, promote/demote its level and sublevel, and include idle focus cases while its main loop is blocked; the production inline-notification path and independent idle tracker must restore the hierarchy. Six empty, clear panels model the owner, ring, title, second client, status bar and tab bar; they have no visible pixels or input. Only the on-screen CoreGraphics list guarantees front-to-back order. Initial AppKit backing/ordering is allowed to settle before testing. Position checks have a 250 ms deadline: they establish correctness, not a visual latency target. All probes run in `just render-smoke` and the signed installation preflight too.

No user application is clicked, focused, dragged, resized, minimized or restarted by these probes. They do not capture screenshots. The probes verify server geometry, handoff and ordering of their own panels; they do not measure end-to-end visual drag latency or establish behavior for foreign applications under load.

The deployment backup directory and observed smoke results are recorded in `deployment-smoke.txt`. No screenshots or user document content are captured by the smoke check. The original HTML investigation remains a source analysis pinned to the original repository revisions; this document describes the later implementation.

The signed native probes showed execution-context sensitivity on this host: launching from Application Support could leave direct positions unchanged, while a byte-identical temporary copy passed. The recipes now verify and run isolated signed copies; they separately verify the actual installed service's path, signature and survival. The cause remains unresolved. Treat the probes as scoped evidence, and use real native dragging under load to accept the running service's visual result.

## Manual QA while using the Mac

Please check these in your normal workflow:

- Float/unfloat a window; ensure it keeps its title and outline while floating and returns cleanly to the screen tabs.
- Activate another application over it: the inactive title/border must sit directly above its own owner and be covered by the newly active app. Active chrome stays above application/drag windows, with i3 status/tab bars above it. Check partial overlaps and click-through of the ring.
- Move and resize through the native controls and the i3 title. Verify toolbar buttons, tabs and content clicks remain usable. Use the external-mode rule if an app's title region is unsuitable.
- Click an inactive window and immediately drag it: focused colors should appear at mouse-down and persist without flashing the previous owner on release. Repeat native title/window dragging under normal workload and load, separately from dragging the painted i3 title. The latest user QA found the managed path mostly stable but native dragging still jiggled under load and raised the owner above its frame. The latest fix uses dedicated layers, inline native-move updates and serialized sampling, while retaining inactive culling; visual acceptance of this revision is pending.
- Minimize, restore, close, hide and quit. Look for orphan surfaces or a title left above an animation.
- Join two floaters, switch their tabs, drag/resize the active member, detach, and restart i3osx to check saved membership.
- Switch Spaces, use native fullscreen and Mission Control, and return. Try different scale displays or unplug a display if that is part of your workflow.
- Reopen an app to evaluate real square corners. Check browsers, custom chrome and video calls independently; do not assume an outline proves the underlying client is square.
- Check that Stop restores the preference, and use Restart to resume. The menu's Dump Window Diagnostics includes floating owners and decoration identities/frames for bug reports.

Remaining platform limits: foreign native chrome is covered rather than removed from its app, native client clipping depends on the app/OS preference, shadows are retained, tab groups do not become one system window, and stacking/Spaces/drag smoothness still require your visual QA on the live desktop.
