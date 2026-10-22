# Window decorations: configuration and QA

Reviewed 23 October 2026 on `feature/i3-window-decorations`. Deployed runtime: `6944e10` (source matches `b88f726`). The [HTML review](retromac-i3-window-decorations-review.html) maps requests to evidence, findings and next work.

Design B is active: external headings and square borders around native windows, with native controls retained. Eligible `ignore`/`floating` rule matches start floating with decorations. Tiled windows have no floating ring. Eligible distinct Settings/dialog/alert/sheet/utility surfaces get a border without an extra heading and stay outside tiling, groups and automatic clamping. Embedded clients without a separate native surface cannot get a separate border. The cursor-accessory filter still needs live Ghostty Caps Lock QA.

Active chrome uses the owner's window level and sublevel + 1; inactive chrome matches its owner's level/sublevel. Top tabs/guards use levels 4/5; the status bar stays 502. Mission Control immediately hides decorations/tabs and pauses tracking. The entry follow/fade experiment was rejected in user QA and reverted.

## Configuration

```toml
[decorations]
enabled = true
floating_titlebar = true
title_height_points = 22.0
border_width_points = 2.0
border_overlap_points = 0.0
square_client_corners = true # default false; explicitly enabled on this Mac

[[decoration_rules]]
bundle_id = "com.example.App"
enabled = false
```

Decoration rules match exact bundle ID and optional raw, case-sensitive `title_contains`. Later matching fields override earlier ones; global `enabled = false` wins for decorations. These rules do not change tiling membership. Reload via the menu or `Hyper-R`.

`square_client_corners` separately applies global `NSConvolutionOverride1=0.5`. You confirmed square corners. Apps may need reopening to adopt it; automation does not reopen them. A typed journal records the original value/type/absence before applying it. Opt-out/stop restores only a still-owned value; external conflicts retain the journal. Decoration exclusions do not scope this global setting. Retired C keys (`titlebar_mode`, `native_titlebar_height`, `corner_mode`, `corner_radius_points`) are ignored.

For ordinary floaters, `Hyper-G` joins a floating tab group and `Hyper-Shift-G` detaches the focused member. Select a tab, drag its heading to move, or right-drag to resize. Members share geometry but remain separate macOS windows. Border-only auxiliary clients cannot join.

## Known limits and review findings

- **P1:** residual native-chrome drag gap under load is not accepted. Current path uses serialized direct reads and a 1 ms follower budget; managed pointer writes are capped at 240 Hz. These intervals are not visual timing guarantees.
- Inactive per-owner fast tracking is paused, but shared 500 ms snapshots and other timers remain. Programmatic inactive movement may leave its frame stale until activation. GPU savings have not been measured.
- Floating-title changes currently fall back to full discovery. Idle follower wakeups exceed its actual idle read cadence. Slow direct-read failures lack fallback-specific backoff; managed AX write failures are not surfaced. See findings F2–F5 and the ordered plan in the [review](retromac-i3-window-decorations-review.html#review-deviations).

## Validation

`just check` and `just smoke` passed on 23 October: 124 tests, formatting, both builds, signature, corner journal and hidden geometry/focus/hierarchy/culling/overview-state checks. Existing installed PID 86079 survived; no deployment occurred. Inventory: one display, one tiled, four floating, one border-only client.

Smoke uses byte-identical signed diagnostic copies and manipulates only their invisible surfaces. It does not drag/focus/resize user windows or invoke real Mission Control/Cmd-Tab. API timing samples and a 250 ms settlement allowance do not establish displayed drag synchrony. Exact results and scope: [review evidence](evidence/review-2026-10-23.json), [raw checks](evidence/review-2026-10-23-checks.txt), [deployment history](deployment-smoke.txt).

Use `just check` and `just smoke` for checks; `just install` deploys after signed render preflight. `i3osx --inspect-client-windows` reads current role/identity/focus/size metadata without printing titles or changing focus.

## Manual acceptance, in priority order

1. Compare rapid native-chrome and managed-heading dragging under load, including reversals/release/right-drag resize. Check visible gaps and whether the frame stays above its owner. The next implementation step is bounded diagnostics correlated with this visual QA.
2. Trigger Ghostty's cursor Caps Lock indicator: no border. Switch between Browser and Settings: only the actual focused owner is active. Check rapid Cmd-Tab and click-and-immediate-drag for lingering focus or old-window flashes.
3. Enter/exit Mission Control: decorations/tabs hide immediately and restore; status placement stays unchanged. No fade is expected.
4. Check alerts, modals, preferences and sheets: one border per distinct surface, no extra heading, no forced movement, clean dismissal. Then check groups, minimize/hide/quit, Spaces/fullscreen and another display. Broader corner compatibility and crash/conflict recovery remain open.
