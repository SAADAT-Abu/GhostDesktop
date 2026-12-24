<!-- @author kongweiguang -->

# GhostDesk UI/UX & Product Design Specification (Single Source of Truth)

## 0. Positioning, North Star & Single Source of Truth

This document is the visual, interaction, and UX baseline for the **GhostDesk** desktop application (built with Rust, GPUI, and `gpui-kit`). Internal crate names, data folders, environment variables, service names, and network identifiers consistently use `ghostdesk`.

**Design North Star: keep the remote desktop canvas as the undisputed hero; deliver near-local, zero-latency control through a restrained, crisp, native desktop interface.**

Core product principles:
- **Refined, uncluttered craft**: clean surface elevation, crisp 1px borders, generous breathing room, clear typographic hierarchy, and zero visual noise.
- **Production-grade reliability**: every control, state, error, and recovery path must close a real end-to-end loop—never fake success or hide degraded states.
- **Tokenized styling & layout**: colors, typography, radii, spacing, layout budgets, and motion durations come exclusively from the theme single source of truth; no ad-hoc hardcoded `#hex` / `rgb()` literals or duplicated styles in business views.

### Brand, Icon & Theme Rules
- **Visible name**: `GhostDesk`.
- **Master icon**: `resources/icons/ghostdesk-1024.png`, paired with `resources/icons/ghostdesk-256.png` (general UI), `resources/icons/ghostdesk-64.png` (at 32px and below), and multi-resolution `resources/icons/ghostdesk.ico` (Windows executable & window icon).
- **Theme identity (Refined GhostDesk Navy)**:
  - **Dark mode**: deep midnight-navy canvas (`#060A18`) with layered obsidian-navy cards (`#0C1329` / `#101A36`), crisp hairline borders (`#1B284D` / `#2B3E70`), subtle top-edge/card highlights, and luminous electric-blue accents (`#3B82F6` / `#559BFF`).
  - **Light mode**: crisp alabaster/cool-white canvas (`#F8FAFF` / `#FFFFFF`) with elevated white cards, refined slate-blue borders (`#DCE4F5`), and focused cobalt accents (`#2563EB`).
  - `neon_cyan` and `neon_violet` appear only in the thin brand hairline under custom title bars (and subtle hero glow accents). All tokens live in `crates/ghostdesk-ui/src/theme/palette.rs` and must pass WCAG contrast checks in `crates/ghostdesk-ui/tests/theme_contrast.rs`.
- **Custom title bars**: every window draws its own title bar. On Linux it requests client-side decorations so the window manager does not add a duplicate title bar.
- **Linux window geometry**: the toolkit reserves 20px of shadow and a 1px border on each side inside the window. Fixed-size windows must account for that margin, and layout code must use `ui_surface::content_size` rather than the raw viewport size.
- **Text overflow invariant**: text alongside sibling elements requires `min_w_0`; rows that may wrap use `flex_wrap`; single-line values use `truncate`. Every view must remain usable at the minimum size of `780 × 520`.

### Single Source of Truth Modules

| Responsibility | Module | Notes |
| --- | --- | --- |
| Semantic colors, radii, typography & derived surfaces | `crates/ghostdesk-ui/src/theme/mod.rs` | `ThemeTokens`, `UI_TRANSITION_DURATION`, state helpers |
| Light & dark palettes and contrast utilities | `crates/ghostdesk-ui/src/theme/palette.rs` | Sole palette literal source; verified against WCAG AA |
| Density & spacing metrics | `crates/ghostdesk-ui/src/theme/metrics.rs` | `UiMetrics` (scales with window `rem`) |
| GPUI Kit theme projection | `crates/ghostdesk-ui/src/theme/kit.rs` | Single projection from `ThemeTokens` into `gpui-kit` |
| Panels, section headers, badges & window chrome | `crates/ghostdesk-ui/src/theme/ui_surface.rs` | Pure layout and surface primitives without business state |
| Floating menus, control center rows & popovers | `crates/ghostdesk-ui/src/theme/ui_popup.rs` | Unified menu/popover surfaces, shadows, and hover states |
| Transitions & reduced-motion gate | `crates/ghostdesk-ui/src/theme/ui_motion.rs` | `140ms` standard transition respecting `reduce_motion` |

---

## 1. Visual & Interaction Principles

1. **Canvas over chrome**: in the remote desktop session window, over 95% of area belongs to the remote screen; the top bar stays slim (`36px`), secondary controls live inside the structured Control Center popover, and exclusive fullscreen yields completely to the remote desktop.
2. **Restraint and clarity**: establish hierarchy through layered surface elevation, 1px hairline dividers, whitespace, and clear visual anchors. Avoid decorative clutter, nested cards inside cards, and unnecessary shadows on static panels.
3. **Zero layout jitter**: switching devices, refreshing LAN peers, updating telemetry, or opening submenus must never insert temporary placeholders that shift existing layout.
4. **Truthful, reversible states**: online/offline, Direct P2P vs. Relay, hardware vs. software codec, 4:4:4 vs. 4:2:0, and View-Only vs. Full Control always reflect live runtime state.
5. **Effortless desktop ergonomics**: consistent keyboard shortcuts, drag-and-drop file transfer onto the remote desktop, one-click ticket/PIN copy, and automatic modifier-key release on blur so keys never stick.

### Anti-Patterns (Explicitly Forbidden)
- Hardcoding `#hex` / `rgb()` color literals in view modules or copy-pasting button/menu styles.
- Styling routine utility actions (Copy, Refresh, Add) as solid `primary` buttons; reserve `primary` for the single focal action (e.g., Connect desktop, Send files).
- Sending key releases over unreliable channels, or rendering both the local and remote cursor simultaneously.
- Letting bulk file transfers stall pointer input or video frames.
- Leaving orphaned encoder/decoder threads, GPU textures, or unrestored virtual displays on close.

### Single-Cursor Ownership & Mode Semantics
- **Global invariant**: `embedded_visible + native_visible + overlay_visible <= 1` at all times. Over local HUDs, modals, popovers, inactive windows, or outside the canvas, always restore the native pointer. Never draw a custom overlay when hiding the native cursor fails, and never override a host-hidden cursor.
- **Capture forms**: `Embedded` (baked into video), `Separate` (excluded from video with synced shape, normalized position, and visibility), and `Excluded` (excluded without reliable metadata). Isolated per stream scope, binding generation, and epoch; presentation transitions wait until the target video frame is presented.
- **`DesktopLocal` / `Smart`**: use `LocalOverlay` (zero-latency local coordinates) when a reliable shape is available, falling back to `NativeLocal` before a shape arrives or when native hiding is unavailable. Backends that can exclude the cursor (such as macOS ScreenCaptureKit) prefer `Excluded + NativeLocal` to prevent double cursors.
- **`RemoteRendered`**: prefer `EmbeddedVideo`; when capture is separate, use `RemoteOverlay` with authoritative host coordinates and fall back cleanly if shape, position, or native hiding is unavailable.
- **`GameRelativeLocked`**: prefer `Excluded / Separate + Hidden` and forward relative motion only; record explicit degradation if forced into embedded mode. View-only mode never injects input.

---

## 2. Window Architecture & Layout Budgets

GhostDesk defines three primary native windows (logical pixels, `1 rem = 16px`):

### 2.1 Main Console Window

Default size `980 × 640` (minimum `780 × 520`), supporting multiple concurrent remote session windows:

```text
┌─────────────────── Custom Titlebar (40px) ────────────────────────┐
│ [Icon] GhostDesk                        [Update*][Account][Settings] | [-][□][×] │
├──────────────────┬────────────────────────────────────────────────┤
│ Sidebar (228px)  │ Main Content Area                              │
│                  │ ┌────────────────────────────────────────────┐ │
│  Quick connect   │ │ [OS] workstation [Online] [Connect][View][⋮]│ │
│                  │ │      Windows · Direct P2P · HEVC · 60Hz    │ │
│ MY DEVICES  2/3▾ │ └────────────────────────────────────────────┘ │
│  ● [W] desk-01   │ Quick tools (2×2 horizontal action card grid)  │
│  ○ [M] studio    │ ┌────────────────────┐ ┌────────────────────┐ │
│                  │ │ File transfer    › │ │ Remote terminal  › │ │
│                  │ └────────────────────┘ └────────────────────┘ │
│                  │ ┌────────────────────┐ ┌────────────────────┐ │
│                  │ │ Port forwarding  › │ │ Power & maint.   › │ │
│                  │ └────────────────────┘ └────────────────────┘ │
│                  │ [ Quick launch | Open standalone ] [Manage…]   │
│                  │ [ VS Code ] [ + Add app ]                      │
└──────────────────┴────────────────────────────────────────────────┘
```

Key behaviors and constraints:
- **Custom Titlebar (`40px`)**: brand icon (`22px`) + `GhostDesk` wordmark on the left, draggable empty region in the middle, global icon buttons on the right (`[Update*]` shown only when an update or error exists, `[Account]`, `[Settings]` with toggle-back behavior), subtle vertical divider, and native window controls, underlined by the `1.5px` cyan-to-violet brand hairline.
- **Minimal Sidebar (`228px`)**: top-level `Quick connect` entry followed directly by the collapsible `My devices` list (online/total count pill and active-session count badge `[N]`). When an inbound remote session is active and the full banner view is collapsed, a prominent accent card (`This computer is being controlled`) pins to the top of the sidebar.
- **Being-Controlled Closed Loop (Console View + Floating Safety Capsule)**:
  - When inbound controllers transition from `0` to `>= 1` (and the user is not editing Settings/Account or a modal), the console switches to the expanded `This computer is being controlled` view showing a live session timer, controller count, `Disconnect all`, collapse control, and per-controller rows grouped by account vs. assist sessions. Returning to `0` controllers restores the previous view.
  - On Windows, a `440 × 44` borderless topmost capsule (`Controlled by <name> HH:MM:SS | [Details] [Collapse] [Disconnect]`) docks bottom-center inside the primary monitor's work area (`rcWork`) with a `16 DIP` margin, uses `WDA_NONE` so the controller can see it (no invisible click traps), stays non-activating (`WS_EX_NOACTIVATE` + `WM_MOUSEACTIVATE`), filters GhostDesk-injected remote input via a same-thread Win32 subclass so remote peers cannot hijack dragging or trigger Disconnect, and binds local button presses to single-use mouse-gesture tokens. macOS docks it at the bottom center of `visibleFrame` with a `16 pt` margin.
  - The capsule collapses to `204 × 32`, which always keeps the status dot, the timer, expand and `Disconnect`. The collapsed state and the position (a `0..=10000` ratio of the work area) are kept in `controlled_banner_prefs.json`, separate from the other settings. Only a completed local drag on Windows saves a position.
  - On Windows the capsule moves out of the way when the controller's pointer reaches it: only to the top or bottom center of the same monitor, at most once every `1200 ms`, never during local interaction, and never saved.
- **Device Detail Workbench**:
  - **Device Command Card**: elevated `theme.surface` card with `44×44` OS badge, device title, status pill (`Online` / `Offline`), single-line technical summary, and clear CTA hierarchy (`Connect desktop` + `View only` + `⋮` when online; `Show remote control window` + outlined danger `Disconnect` + active session strip when connected; `Wake on LAN` or disabled `Device offline` when offline). Open menus mount an `.occlude()` backdrop to block click-through.
  - **2×2 Quick Tools Grid**: `File transfer`, `Remote terminal`, `Port forwarding`, and `Power & maintenance`. Online tools open lightweight QUIC channels without starting video; offline state informs honestly while still allowing offline Port forwarding preconfiguration and Wake-on-LAN / confirmed Restart / Shutdown actions.
  - **Quick Apps**: segmented `[ Quick launch | Open standalone ]` switch with `Manage apps…`, remembering the last saved tab per device (up to 24 apps per group, independently ordered). Add/Manage modals mount centered `.occlude()` overlays with keyboard navigation (`↑/↓`, `Space`, `Enter`, `Tab`/`Shift+Tab` focus trap, `Esc` to close and restore focus), IME composition awareness, and generation guards against stale async responses.
- **Account & Sync View**: inline editable self-hosted server URL (shared with `Settings → Network`), sign-in / registration toggle, quiet note explaining LAN/P2P usage without an account, and local `EndpointId` copy. Signed-in view shows username, server URL, sync status, `Sync devices now`, and `Sign out`. All network work runs off the UI thread.
- **Quick Connect View**:
  - **Focus Connect Card**: unified command bar combining `[ Paste a ticket or invite ]`, `[ PIN or password ]`, and primary `[ Connect ]` CTA, with optional automatic clipboard share-invite parsing and persistent recent-target chips (click to fill, star, remove, clear).
  - **Symmetric 50/50 Lower Cards**: left `This computer` card (status pill, `Allow external access` switch, monospace ticket box with copy, 6-digit grouped temporary PIN with visibility toggle & refresh, and primary `Copy invite` / `Copy ticket` / `Go to security settings` button); right `Nearby devices` card listing mDNS LAN peers with OS icon, address summary, `LAN direct` tag, and `Connect` button.
- **6-Tab Auto-Save Settings (`General` | `Security` | `Keyboard` | `Network` | `Drivers` | `About`)**:
  - Changes auto-save immediately with a stable status indicator (no layout shift).
  - `General`: device name, theme (`Light` / `Dark` / `System`), reduce motion, launch at login, prevent sleep, clipboard invite auto-detect, host service toggle, and hardware codec diagnostics.
  - `Security`: same-account access, allow external access, verification mode (Temporary PIN / Unattended password / Both), encrypted Vault unattended password setup, login screen access on Linux (same password, own ticket), PIN rotation interval, and file transfer permissions during assist.
  - `Keyboard`: shortcut reference (with `Reset defaults`) and macOS remote modifier remapping.
  - `Network`: self-hosted server URL + live connectivity probe, Iroh relay policy (`Default N0` / `Custom relay` / `LAN direct only`), custom relay URL, and LAN mDNS discovery toggle.
  - `Drivers` (Windows): virtual display driver and virtual microphone driver cards with native `Select` pickers, one-click MttVDD / Steam WHQL setup, and official HTTPS download links.
  - `About`: GhostDesk version, copyable build info, platform, `GPL-3.0-or-later` license, and Ed25519-signed in-app self-updater with non-blocking `360px` bottom-right update toast.
- **File Transfer Drawer & Dual-Pane Window**: non-destructive `400px` right drawer or full dual-pane browser with async directory listing, `BLAKE3` resumable streaming transfers, cancel confirmation, retry, and clear-finished action.
- **Port Forwarding Modal**: centered `540px` modal (max height `500px`, `.occlude()` backdrop) available from both Console and Session windows, with quick service presets (`SSH 22`, `RDP 3389`, `MySQL 3306`, `Redis 6379`, `Web 5173/8080`), local port conflict checks, jump-host IP targeting, one-click local address copy, and per-device persistence.
- **Native GPUI Remote Terminal**: zero-WebView monospace cell grid supporting up to **5 named persistent sessions** with `1 MiB` history replay, theme-adaptive ANSI palette, blinking cursor, scrollback, drag-selection copy, clipboard paste, and responsive resize.

### 2.2 Remote Desktop Session Window

Independent native window opening sized and centered for the remote display, supporting multiple concurrent device windows and **per-display tear-off windows** on a single connection:

```text
┌─────────────────────────────────────────────────────────────────────────────────┐
│ [Icon] desk-01 [Display 1 (PHL 279P1)][Virtual 1 ×][+][▾]  ▂▄▆ 00:01:11 [Mic][Vol][Shield][Control Center] │-□×│
├─────────────────────────────────────────────────────────────────────────────────┤
│                                                                                 │
│                      End-to-End GPU Remote Desktop Canvas                       │
│                                                                                 │
│                                              ┌────────────────────────────┐     │
│                                              │ ● P2P LAN         00:01:11 │     │
│                                              │ FPS   60 fps  Bitrate 12.4 │     │
│                                              │ RTT     2 ms  Frame  7.2ms │     │
│                                              │ Loss    0.0%  2K · HEVC HW │     │
│                                              └────────────────────────────┘     │
└─────────────────────────────────────────────────────────────────────────────────┘
```

Key behaviors and constraints:
- **Slim Multi-Tab Topbar (`36px`)**:
  - Left: `20px` brand mark, target device name, browser-style bottom-attached display tabs (with EDID model names, inline tear-off for multi-monitor, and close `×` on virtual displays), `[+]` to create an extended virtual display (lowest unused slot, up to 3 extended / 5 total), `[▾]` display switcher menu, and drag region.
  - Right: clickable signal bars + elapsed timer (opens Link & Performance popover with plain-language diagnostics and one-click copy), active port-forward count pill / View-Only badge, `[Mic]` shortcut, `[Audio mute]` shortcut, **`[Security Shield]`** (3-state: `ShieldCheck` protected, `ShieldAlert` advisory, `ShieldKeyhole` encrypted baseline, opening 4 quick security toggles), **`[Control Center]`** trigger, `[Full screen]` button (hidden in the compact window), and native window controls. Compact `520×340` mode condenses right-side buttons to preserve display tabs. Terminal states (`Failed` / `Closed`) disable topbar popovers.
- **5-Tab Control Center Panel (`364px` wide, responsive on small windows)**:
  - Anchored `Anchor::TopRight` with an `.occlude()` backdrop, top segmented tabs (`Quality`, `Display`, `Audio`, `Security`, `Tools`, navigable via click or `←`/`→`/`1`–`5`), scrollable body, and pinned footer (`Next screen`, danger `End Control`):
    1. **`Quality`** (default): bitrate presets (`Auto / Smooth / Balanced / High / Custom` with inline `1–500 Mbps` slider), target FPS (`30 / 60 / 90 / 144`), chroma & codec (`4:2:0 / 4:4:4`, `HEVC / H.264`, `10-bit HDR`, `Hardware acceleration`), and `Prefer encrypted relay`.
    2. **`Display`**: display selector, mutually exclusive resolution modes (`Match local / Remote native / Fit window / Specific resolution` 2-column grid), DPI scaling (`100%–200%+`), virtual display controls, window fit (`Fit window / 1:1 native pixels`), always-on-top, compact window, and opacity (`100%/80%/60%/40%`).
    3. **`Audio`**: local playback volume (mute toggle + `0–100%` slider), remote sound toggle, output device picker, and mutually exclusive virtual microphone / voice intercom controls + input device picker.
    4. **`Security`**: privacy curtain (`Off / Privacy curtain / Power off displays`), session protection switches (`Lock remote input`, `Mute remote speakers`, `Auto-lock on disconnect`, `Restore remote volume`), and `Send Ctrl+Alt+Del`.
    5. **`Tools`**: 2×2 action tiles (`File transfer`, `Remote terminal`, `Port forwarding`, `Screenshot`), input/peripheral toggles (`View-only`, `Relative game mouse`, `High-refresh game mode`, `Bidirectional clipboard`, `Pass system shortcuts`, cursor mode `Auto / Remote / Local`, `Keyboard settings…`), diagnostics (`Performance HUD`, `Hide fullscreen bar`, `Refresh frame`, `Export diagnostics`), and danger zone (`Restart remote…` / `Shut down remote…`).
- **Performance Telemetry HUD**: dark frosted glass (`alpha 0.72`, pointer-transparent), pinned bottom-right (`right: 12px`, `bottom: 18px`). At standard window heights, Control Center reserves `144px` bottom clearance so it never overlaps the HUD; on very short windows, opening popovers temporarily hides the HUD.
- **Exclusive Fullscreen**: top-center floating bar replaces the `36px` topbar; native toggles deduplicate within `600ms`; entering fullscreen reveals the bar for `2500ms` (`140ms` transition); moving to the top `4px` edge reveals it; clicking the remote canvas dismisses temporary reveal and forwards the click; `Ctrl+Alt+M` opens Control Center even under relative mouse lock.

### 2.3 Standalone Application Window (Windows 11)

- **Window identity**: each remote app window maps to a dedicated native GPUI shell with a `36px` topbar (app icon, app & device title, `⋯` menu, local window controls) and independent taskbar grouping without display tabs or desktop toolbars.
- **Lifecycle, focus & soft/hard barriers**:
  - Waiting for first frame displays a centered waiting card and offers a `Retry` (`RequestIdr`) action after 5 seconds.
  - Background previews stream live without overlays or hover-stealing focus; only explicit activation/clicks trigger a bounded `~500ms` activation request.
  - Occlusion or focus loss shows a compact bottom-center recovery capsule (`Activating…`, `Remote window inactive / Resume control`, `Remote window occluded / Resume control`, `Move the blocking window on the remote host / Retry`) using `popup_surface`, `border_strong`, `shadow_lg()`, and WCAG-compliant accent button contrast.
  - Hard barriers (minimized, resource-paused, lock screen, secure desktop, capture error) clear the texture and display a full recovery overlay.
  - Resizing previews at most every `50ms` and commits after `150ms` idle (immediately on maximize), preserving held keys/drags across pure geometry changes.
  - `Ctrl+Alt+M` toggles the `⋯` menu; closing locally (`×` / `Alt+F4`) detaches the shell without terminating the remote app, and closing the last shell releases the shared connection.

---

## 3. Semantic Color & Metric Tokens

### 3.1 Color Tokens (Refined GhostDesk Navy — Sole Literal Source in `theme/palette.rs`)

| Semantic Token | Light Mode | Dark Mode | Role |
| --- | --- | --- | --- |
| `background` | `#F8FAFF` | `#060A18` | Main window & content backdrop |
| `sidebar` | `#EFF4FF` | `#040712` | Left navigation & session topbar surface |
| `surface` | `#FFFFFF` | `#0C1329` | Elevated cards, command bars, primary containers |
| `surface_subtle` | `#F3F6FE` | `#090F22` | Secondary inset panels, badges, subtle wells |
| `hover` | `#E6EEFF` | `#162246` | Neutral interactive hover tint |
| `selected` | `#DBE7FF` | `#172B5E` | Active nav, selected pills, persistent highlights |
| `foreground` | `#0B132B` | `#EEF4FF` | Primary text & headings |
| `muted` | `#4A587D` | `#9BAED6` | Secondary copy & default icon color |
| `subtle` | `#6E7DA3` | `#7487B4` | Hints, shortcut captions, weak metadata |
| `border` | `#DDE5F7` | `#1A264A` | Structural 1px dividers |
| `border_strong` | `#C3D1F0` | `#2B3E70` | Controls, inputs, elevated card borders |
| `accent` | `#2563EB` | `#3B82F6` | Focus rings, checked states, brand primary CTA |
| `accent_hover` | `#1D4ED8` | `#559BFF` | Primary button hover state |
| `accent_soft` | `rgba(37,99,235,0.10)` | `rgba(59,130,246,0.18)` | Soft status tags & active banner fill |
| `neon_cyan` | `#0EA5E9` | `#38BDF8` | Brand hairline left stop |
| `neon_violet` | `#7C3AED` | `#8B5CF6` | Brand hairline right stop |
| `success` / `success_text` | `#16A34A` / `#166534` | `#22C55E` / `#4ADE80` | Online dots, direct P2P & ready status text |
| `warning` / `warning_text` | `#D97706` / `#92400E` | `#F59E0B` / `#FBBF24` | Relay fallback & permission advisories |
| `danger` | `#C81E1E` | `#F87171` | Disconnect, delete, and destructive errors |
| `popup_surface` | `#FFFFFF` | `#0F1836` | Control Center, menus, popovers, toasts |

### 3.2 Typography, Radii & Motion

- **Fonts**: Windows prefers `Segoe UI`; macOS and Linux use system sans-serif. Monospace (`Cascadia Code` / `Menlo` / `DejaVu Sans Mono`) is used strictly for `EndpointId`, tickets, PINs, shortcuts, telemetry HUD, and numeric rates/latencies.
- **Type scale (`1 rem = 16px`)**: `text_xs = 12px`, `text_sm = 13px`, `text_body = 14px`, `text_heading = 16px`, `text_title = 20px`.
- **Radii**: `radius_sm = 5px`, `radius_ctrl = 7px`, `radius_panel = 12px`, `radius_window = 12px` (concentric nested radii).
- **Motion**: `UI_TRANSITION_DURATION = 140ms`, strictly honoring `cx.reduce_motion()` and user preferences.

---

## 4. UX State Closed-Loop Matrix

| State | Surface | Guarantees | Forbidden |
| --- | --- | --- | --- |
| Connecting (staged) | Centered session card | Shows live stage (Discovering → Hole-punching → Authenticating → Negotiating) + `Cancel` | Fake progress bars or leaked connections after cancel |
| Direct → Relay fallback | Topbar signal tooltip + HUD | Truthfully labels `P2P DIRECT` vs. `RELAY (ENCRYPTED)` and adapts bitrate smoothly | Masquerading relay as direct or flashing reconnects |
| Disconnected / Reconnecting | Top-edge non-destructive bar | Keeps dimmed last frame, prevents concurrent retries, offers `Retry now` & `Exit` | Dropping targets, spawning duplicate retries, or keeping held keys |
| Auth failed / Rejected | Entry form or failed overlay | Clear plain-English reason (expired PIN, wrong password, rejected) + retry | Raw error codes or infinite retry loops triggering lockout |
| View-only mode | Topbar badge & Control Center | Full viewing, zoom, monitor switching, and HUD while blocking all remote input injection | Silently injecting keys or spamming click error popups |
| UAC / UIPI elevation needed | Top-edge session banner | Explains elevated window requirement and offers one-click service elevation + seamless reconnect | Unexplained black screen or full-screen red error flash |
| Offline device | Device command card | Shows `Offline`, offers `Wake on LAN` when configured | Disabling the whole page or hanging until timeout |
| Being controlled | Expanded console view + sidebar card + floating capsule | Real-time controller name, duration, per-session & global disconnect, remote-input-proof Windows capsule | Silent remote access or remote hijack of the capsule |
| Closing / Exiting | Instant UI transition + bounded teardown | Single shared `ShutdownDeadline` tears down codecs, capture, Iroh, and virtual display topology | Orphaned threads, ports, or black virtual displays |

---

## 5. Keyboard, Focus, IME & Shortcut Contract

- **Capture scope**: when the session canvas is focused in control mode, `GhostDeskRemoteCaptured` forwards all physical scan codes to the remote host except local reserved shortcuts.
- **Local reserved shortcuts (highest priority, never forwarded)**:
  - `Ctrl+Alt+F` (or `Ctrl+Alt+F11`): toggle exclusive fullscreen (`F11` alone goes to remote)
  - `Ctrl+Alt+←` / `Ctrl+Alt+→`: switch previous / next remote display
  - `Ctrl+Alt+M`: toggle Control Center / app menu
  - `Ctrl+Alt+U`: toggle compact window mode
  - `Ctrl+Alt+T`: open remote terminal
  - `Alt+Shift+V`: toggle view-only mode
  - `Ctrl+Alt+Enter`: toggle relative game mouse lock
  - `Ctrl+Alt+H`: toggle performance telemetry HUD
  - `Ctrl+Alt+G`: toggle fullscreen floating bar
  - `Ctrl+Alt+Break` / `Ctrl+Alt+End`: send `Ctrl+Alt+Del` to remote host
- **IME compatibility**: local console inputs and remote canvas input are strictly separated; the remote canvas forwards physical scan codes for remote IMEs with Unicode fallback for paste and special characters.
- **Anti-stuck-key rule**: blur, local shortcut activation, local modal open, reconnect, or `SessionGeneration` increment immediately sends `ReleaseAllModifiers`.

---

## 6. Visual Acceptance Checklist

Before completing any UI milestone, verify both **Light** and **Dark** themes:
1. Main console (`40px` titlebar + brand hairline + `[Update*][Account][Settings]`, `228px` sidebar, elevated device command card, `2×2` quick tools grid, quick apps bar, Quick Connect 3-section layout, 6-tab Settings, Account sync, File transfer drawer, Port forwarding modal, and Native Terminal) renders with zero overflow, zero clipping at `780×520`, and zero hardcoded color literals.
2. Remote session window (`36px` slim topbar, display tabs + virtual display controls, telemetry popover, Security Shield, `364px` 5-tab Control Center, bottom-right frosted HUD with zero overlap, and fullscreen floating bar) stays crisp even at `520×340`.
3. All contrast tests (`theme_contrast.rs`) and full workspace CI (`cargo xtask ci`) pass cleanly.
