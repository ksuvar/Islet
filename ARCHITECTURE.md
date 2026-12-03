# Islet architecture contract

Islet Desktop ("Islet" for short in code and docs) is a Windows 10/11 dynamic-island / notch app written in Rust.
The product name shown to users is "Islet Desktop". Internal names (islet.exe, `%APPDATA%\Islet`, registry keys,
the AppUserModelID `Islet.App`, window classes, settings keys, the repo and release file names) stay "Islet".
The logo is `assets/islet.svg`, and `tools/icon.ps1` renders `assets/png/*.png`, `assets/social.png` and
`assets/islet.ico` from it.
It is free software under GPL-3.0-or-later (see LICENSE). **Rules for everyone working on this repo:**

- Original work only. Never decompile, disassemble, or copy code, strings, images, icons or fonts from any other
  product. All wording, icons and visuals are our own. Never name other commercial notch apps in code, docs,
  commits or UI. (Contributors with local design notes keep them in the git-ignored `.local/` folder.)
- This repo is PUBLIC (GPL-3.0-or-later): no personal paths, emails, tokens or machine-specific data in committed files.
- Anonymity: no real names, emails, usernames, machine names, user paths (C:\Users\...) or other personal data
  in code, docs, tests, screenshots or commit messages. Copyright lines say "The Islet Authors".
- Commits: author is the repo's configured git identity; no co-author trailers or tool signatures in commits or docs.
- Fonts: system fonts (Segoe UI Variable, Segoe Fluent Icons, Cascadia Mono) by default. OFL fonts (Geist, Inter,
  Roboto, Noto Sans, Manrope, Nunito) may be downloaded from their official upstream releases into `assets/fonts/`.
- Performance is the product. Idle = 0% CPU (block in GetMessage, no polling timers faster than 1 s unless a feature
  is visibly animating). Everything draws on the GPU (D3D11 + Direct2D + DirectComposition). Target < 40 MB RAM
  with the settings window closed. Heavy subsystems (WebView2, capture, recording) load on demand and are released.
- `cargo build --release` must succeed with zero warnings before any hand-off. `cargo clippy` clean is a goal.

## Stack

- `windows` / `windows-core` 0.101 (Win32 + WinRT). No other GUI framework.
- `serde` + `serde_json` for settings and IPC.
- Settings window: WebView2 (`webview2-com`) hosting embedded HTML/CSS/JS from `src/settings_ui/web/`
  (packed into the exe by `build.rs`, unpacked while the window is open; `SetVirtualHostNameToFolderMapping` is NOT used; use
  `NavigateToString` or `WebResourceRequested` on `https://islet.local/`). Created when opened, destroyed on close.
- Small, well-known crates only when they save real work (e.g. `qrcode`, `image` decoding is NOT needed; use WIC).

## Process model

- One process, single-instance (named mutex `Local\Islet.SingleInstance`; a second launch forwards its argv to the
  first via `WM_COPYDATA` and exits; used for `islet.exe --tile ...`, `--shelf <file>`, `--settings`).
  Two helper modes branch in `main` before any of that: `--watchdog` (crash.rs) and `--xaml-attach`
  (the styler's one-shot `InitializeXamlDiagnosticsEx` call, so XAML never loads into the main process).
- UI thread: owns all windows, the renderer and all feature state. Runs `app::run()`.
- Services: produce data (media, audio, notifications, stats...) on ONE shared service thread (COM MTA), started and
  stopped by settings; they never touch UI state. They send `Event`s through `app::Sender` (an `mpsc::Sender<Event>` +
  `PostMessageW(hwnd_msg, WM_APP_WAKE)`). The HTTP listeners have no thread of their own: their sockets signal the shared system wait thread
  (`services/wait.rs`), and connections get short-lived threads.
- COM: UI thread is STA (OleInitialize, required by WebView2 and drag&drop). The service thread is MTA.

## Source layout

```
src/
  main.rs                --watchdog branch, single instance, COM, DPI awareness, panic hook -> log + crash report, app::run()
  crash.rs               crash reports, crash-loop counter, the --watchdog companion, native task dialog (`crash::ask`)
  app.rs                 App, Ctx, message loop, timers, event dispatch, frame scheduling
  event.rs               enum Event (all cross-module events), Sender
  log.rs                 append-only log in %APPDATA%\Islet\islet.log (rotates at 1 MB)
  shell.rs               tray icon, popup menus, run-at-startup (HKCU Run), app icon (icon resource 1), argv forwarding
  uninstall.rs           "Uninstall Islet" (tray, About): confirm dialog, leftovers (agent hooks, perf group, extracted DLL), then the installed setup or portable self-cleanup
  settings/mod.rs        Settings (serde, #[serde(default)] everywhere), load/save (atomic + .bak), apply/notify
  i18n/mod.rs            t("key") lookup; strings in i18n/<lang>/<feature>.json (merged); en + tr complete, others fall back to en
  gfx/
    mod.rs               Gpu (shared D3D11/D2D/DWrite/WIC factories), Surface (per-window DComp swapchain), frame pacing
    draw.rs              Canvas helpers: rounded rects, squircle/notch paths, text, icons, images, gradients
    material/mod.rs      Material trait + Backdrop + REGISTRY (one line per material); one file per material:
    material/solid.rs    Black, Graphite, Pure white, Acrylic look, tinted themes
    material/oled.rs     OLED black: no grey fills, dimmed text, 1-2 px pixel-shift orbit
    material/glass.rs    Glass ("LiquidGlass"): backdrop capture (WGC, own windows excluded) + light blur + adaptation
    material/lens.rs     Glass slab from the shape alone: bevel height field, refraction map, caustic, rim light, shades (GPU)
    controls.rs          Shared Fluent controls: Slider, Toggle, Button/icon button, Segmented, TextInput, Tooltip
    a11y.rs              Minimal UI Automation provider (name / control type / value of the focused thing per window)
    anim.rs              Spring (critically damped / bouncy), tweens, Motion settings (Fluid/Balanced/Saver, reduce motion)
  island/
    mod.rs               Island window(s) per monitor, placement, hit-testing, hover/open state machine
    shape.rs             Pill / Notch geometry, morphing between Resting / Hud / Notice / Card sizes
    activity.rs          Activity trait + arbiter: what owns the resting pill (music, call, timer, agent, download...)
    tabs/mod.rs          Tab trait + tab bar; one file per tab (music.rs, web.rs, notifications.rs, files.rs, ...)
  huds/                  volume, brightness, battery, bluetooth, lockkeys, mic
  services/              Service trait + SERVICES table (shared thread); media, audio, http (local + LAN listener), ...
                         update.rs: daily GitHub release check (opt-out), Update tab, SHA-256 checked /S upgrade
  taskbar/               custom taskbar, dock magnification, previews, start menu, alt-tab
  widgets/               widget trait + all widgets (island + desktop)
  settings_ui/           WebView2 host serving web/ on https://islet.local/: index.html, app.css, app.js (IPC, page
                         registry, sidebar, search), controls.js (setting rows), pages/<section>.js (one per page)
tools/footprint.ps1      120 s idle sample (CPU, private WS, private bytes, threads, handles, GPU) vs the budget
tools/build.ps1          release build: styler DLL, app (embeds the DLL: ISLET_EMBED_STYLER), setup/ (embeds both);
                         dist\: IsletSetup-<v>.exe, Islet-<v>-portable.exe, -Zip zip, .sha256 each + SHA256SUMS.txt; checks imports
tools/icon.ps1           renders assets/islet.ico (16-256 px) from assets/islet.svg with headless Edge; tools/winres.rs writes the .res
                         (icon + VERSIONINFO) that build.rs and setup/build.rs link (no rc.exe)
setup/                   per-user installer / silent upgrade (/S) / uninstaller, its own workspace; static CRT via .cargo/config.toml
.github/workflows/release.yml  v* tag: tests, build, provenance attestation per file, GitHub Release with all dist\ files;
                         workflow_dispatch = dry run (artifact upload only); build job read-only, publish job writes;
                         files are not code signed
```

## Core interfaces (owned by the foundation; features implement them)

```rust
// event.rs
pub enum Event { SettingsChanged(Vec<&'static str>), Media(MediaState), Volume{..}, Notice(Notice),
                 Agent(AgentEvent), Hotkey(Action), Wake, Custom(&'static str, serde_json::Value), ... }

// app.rs
pub trait Feature {
    fn id(&self) -> &'static str;
    fn init(&mut self, ctx: &mut Ctx) {}
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {}
    /// Called once per frame while the frame scheduler is running; return true to keep animating.
    fn tick(&mut self, ctx: &mut Ctx, dt: f32) -> bool { false }
    fn shutdown(&mut self, ctx: &mut Ctx) {}
}
// Ctx gives: settings (read), settings_mut (write+save+notify), sender, timers (set/kill by id),
// request_frame(), island handle (push_notice, set_activity, open_tab), gpu, i18n.

// island/activity.rs
pub trait Activity { fn priority(&self) -> u8; fn pill_width(&self) -> f32;
    fn draw_pill(&self, c: &mut Canvas, r: Rect, t: f32); fn on_click(&mut self, ctx: &mut Ctx) {} }

// island/tabs/mod.rs
pub trait Tab { fn id(&self) -> &'static str; fn icon(&self) -> char /* Segoe Fluent Icons */;
    fn enabled(&self, s: &Settings) -> bool; fn size(&self) -> (f32, f32);
    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32);
    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool; fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool;
    fn key(&mut self, ctx: &mut Ctx, k: Key) -> bool { false } }
```

Registration: every feature/tab/widget/hud is added with ONE line in `app.rs::register_all()` (features),
`island/tabs/mod.rs::all_tabs()` (tabs) or `widgets/mod.rs::all_widgets()` (widgets). Merge conflicts there are
expected and trivial.

## Foundation as built (read before adding a feature)

Where to register (one line each; nothing else is shared):
feature `app.rs::register_all()` · HUD `huds/mod.rs::register()` · service `services/mod.rs::SERVICES` ·
tab `island/tabs/mod.rs::all_tabs()` · widget `widgets/mod.rs::all_widgets()` · taskbar `taskbar/mod.rs::register()` ·
material `gfx/material/mod.rs::REGISTRY` · settings page `settings_ui/mod.rs::pages!` (+ `web/pages/<id>.js`) ·
strings file `i18n/mod.rs::files!` (+ `i18n/en/<feature>.json`, `i18n/tr/<feature>.json`).

Contract details (they supersede the sketch above where they differ):
- `Event::Action(Action)` carries hotkeys, tray/menu commands and settings-UI actions (`Action::Ipc(name, arg)`).
  `Event::Timer(name)` delivers named timers. `Event::SettingsChanged(Vec<String>)` carries dotted paths.
  `Event::Volume { level, muted, initial }` (`initial` = first reading after binding a device, never a HUD).
  `Event::WinMsg { msg, wparam, lparam, data }` forwards WM_HOTKEY (RegisterHotKey on `ctx.hwnd`),
  WM_CLIPBOARDUPDATE, WM_POWERBROADCAST, WM_DEVICECHANGE, WM_WTSSESSION_CHANGE and registered messages from the
  message window (`data` = copy of the struct `lparam` pointed to, for power-setting and DBT_* messages).
  `Action::Restart(safe)` (settings IPC `restart`, arg `"safe"`) quits, releases the mutex and starts a new Islet.
  WM_CLOSE on the message window and WM_ENDSESSION quit cleanly (pending settings are saved, no crash dialog);
  island and feature windows ignore WM_CLOSE.
- `Ctx`: `settings()`, `update_settings(path, |s| ..)`, `set_setting(path, json)` (validated, used by IPC),
  `request_frame()`, `emit(ev)` (same thread, right after the current event), `timers.set(name, ms, repeat)` /
  `kill(name)`, `sender` (clone it into threads), `gpu` (`Rc<Gpu>`; key cached bitmaps by `gpu.generation`),
  `island` (`IslandHandle`), `hwnd` (message window, menu owner). Settings save 400 ms after the last change.
  `app::schedule_trim(ctx, ms)` trims caches + working set after transient work. Timer ids are never reused, so a
  killed timer's queued tick is dropped. `device_lost()`: a feature window's draw failed with
  `gfx::is_device_lost`; the app re-creates the GPU (hardware, else WARP; retries back off 0.5 s .. 30 s) and sends
  `Event::GpuReset` (rebuild `window.surface` and GPU caches then).
- `IslandHandle`: `push_notice`, `show_hud(id, Box<dyn HudView>, ms)`, `set_activity(id, Box<dyn Activity>)`,
  `clear_activity`, `open_tab(id)`, `open` / `close` / `toggle`, `set_hidden`, `is_open()`, `current_tab()`,
  `request_focus(bool)` (keys reach `Tab::key`, Esc closes, focus goes back on close), `hold_open(bool)` (tab popups /
  dialogs), `card_rect()` + `card_hwnd()` (anchor popups: `window::popup_rect`, `window::Opts::parent`),
  `drag_out(paths)` (shell drag of files out of the card), `set_bar_item(id, left, Some(Box<dyn BarItem>))` (Bar mode),
  `anchor_rect()` (open card, else the main pill or strip, screen px; the Settings open animation starts there).
- `Tab` additionally has `title()`, `draw_backdrop()`, `on_event()`, `shown(visible)` (start/stop timers there),
  `animating()`, `key(Key)`, `drag(&Drag)` (Enter/Over/Leave/Drop; Enter only knows `offers_files` / `offers_text`,
  Drop carries `files` / `text`; drops answer COPY or LINK, never MOVE). Pointer coordinates use the same
  local DIP space as the `r` passed to `draw`. A press inside the card captures the pointer (drags keep reporting
  `Move` outside the card and do not close it). A `size()` change re-lays out and grows the surface.
- `Activity::on_click` returns `bool` (handled); only delivered in Bar mode (the floating pill is click-through).
  Priorities: 0 resting content, 10 downloads/exports, 20 music, 30 timers, 40 agents, 50 calls, 60 recording/sensors.
- `Event::SettingsChanged(paths)` may carry a whole section (`"island"`) or `""`: test with
  `settings::touched(paths, "island.position")`, never `starts_with`. `settings.runtime` holds session-only flags
  (`safe_mode` from `--safe`), never saved; safe mode forces WARP, no Glass, no Bar AppBar, no HTTP listeners.
- Services (`services/mod.rs`): `Def { id, wanted: fn(&Settings) -> bool, make }` in `SERVICES`; the app re-evaluates
  `wanted` at start and after every settings change and starts/stops the service on the shared MTA thread
  (`Service::start(&ServiceCtx { out, settings })`, `stop`, `settings_changed`). Reach a running service from any
  thread with `services::call::<T>(id, |svc| ..)`; WinRT/COM callbacks only queue such a call (no thread per event).
- HTTP (`services/http.rs`): `http::route(Scope::Local | Scope::Lan, method, path_prefix, max_body, |req| Response)`;
  `Response::event(ev)` delivers an `Event` to the UI thread. Local = 127.0.0.1:`tools.port` (47900), bound on the
  first route, closed with the last; requests with `Origin` / `Sec-Fetch-*` or a foreign `Host` get 403. LAN =
  0.0.0.0:`panels.lan_port`, only while a LAN route exists; LAN handlers authenticate every request themselves.
  Each connection has an overall deadline (10 s + 1 s per 256 KB of body); LAN connections get a thread each (max 8).
- Materials (`gfx/material/`): `trait Material { paint(&mut self, &mut Canvas, &Backdrop), palette, animating,
  pointer, pixel_shift, set_paused }`; `Backdrop` = shape geometry, body rect, monitor rect, screen origin + px/DIP,
  time. The island never matches on a material. `paint` may change `c.pal` for that window (Glass over a bright
  backdrop uses the light palette), so content reads `c.pal` after `paint`, never a palette taken before it. OLED's `pixel_shift` orbits 0-2 px (one px every 3 min); the island
  re-asks every minute and moves the content only (the shape stays on the screen edge). `Backdrop::stroke_rim` outlines
  a shape except along screen edges; `material::halo` is extra window room a material paints into (Glass shadow). `set_paused(true)` while the island is hidden or a game is in front (stop capture).
- Frames: a requested redraw (`ctx.request_frame()`) draws every island window; otherwise only windows whose springs
  or rect moved, or whose content animates, are drawn. Unchanged windows are not presented; the first presented window
  waits for vsync, the rest present immediately; with no vsync'd present the loop waits on `DwmFlush`.
  `Surface::rebuild` (device loss) releases the old DComp target before binding a new one.
- Controls (`gfx/controls.rs`): keep the control in tab state, `draw(c, rect, alpha)`, forward `pointer` / `wheel` /
  `key`, act on `Change::{Redraw, Value, Commit}`, keep frames while `animating()`. `TextInput` gets IME results and
  surrogate pairs combined by `window::translate`; place the IME window with `ctx.island.ime_caret(caret_rect)`.
  Accessibility: `Tab::access()` returns the focused control's `access()`; the island exposes it through UI Automation
  (`gfx/a11y.rs`, answered on `WM_GETOBJECT`; feature windows do the same via `a11y::set(hwnd, ..)`).
- Settings window: assets embedded and served on `https://islet.local/` (WebResourceRequested); only messages from that
  origin are accepted. Pages register with `Islet.page(id, ui => [ui.toggle("path"), ui.select("path", values), ...])`;
  labels are i18n keys `s.<path>` / `c.<value>` / `h.<group>`; a unit test checks every path, choice and label.
- Island input (`island/mod.rs` module doc, `island/hover.rs`): far from the pointer an island window is hit-testable
  but only senses the pointer arriving; that registers Raw Input (`RIDEV_INPUTSINK` on the message window) and makes
  closed windows click-through. While armed, hover is decided by geometry on every raw packet, the open timer and a
  250 ms watchdog while a card is open; `hover::Intent` opens on rest (open delay, +200 ms over maximized windows,
  any button cancels). Leaving the band around the windows unregisters. If Raw Input cannot be registered, closed
  windows stay click-through for the session. The open card takes clicks only inside its
  shape (window region). Bar-mode pill and the fullscreen handle take clicks. A card opened by hotkey/tray closes
  after 6 s unless entered, held, captured or focused.
- Per-monitor mode (`island/fullscreen.rs`, `SetWinEventHook(WINEVENT_OUTOFCONTEXT)`: foreground, minimize, location
  of the foreground process; never polled): Normal / Slim (maximized window under the island) / Handle (fullscreen
  app) / Hidden (fullscreen game, rules, options); a maximized window with a caption or sizing frame is never
  fullscreen. The location hook is dropped while a game or "hide" rule hides the island. `fullscreen::decide` is the pure policy;
  `fullscreen::set_game_classifier` replaces the default game test (the gaming feature plugs in ETW there).
  `Event::GameFullscreen(bool, exe)` fires when a fullscreen game comes to / leaves the front.
- Bar mode (`island/bar.rs`): AppBar on the main monitor, registered only while the bar is shown (hidden = no
  reserved band); left zone = focused app name + left items, right zone = right items (`BarItem`).
- Feature-owned windows (`window.rs`): `window::Window::new(&ctx.gpu, Opts { owner, .. })` is a layered DComp window
  with a `Surface`; its input arrives as `Event::Window(WindowInput { owner, .. })`.
- Popup menus (`shell::popup_menu`) follow the Windows apps theme (dark/light).
- Crash safety (`crash.rs`): `app::run` starts `islet.exe --watchdog <pid> <msg hwnd> <lang> <process> <event>` and
  keeps a `Local\Islet.Watchdog.<pid>` event it sets on clean quit (`crash::release_watchdog`, before anything shuts
  down). The watchdog inherits the process and event handles (an exit during start-up is still seen), branches in
  `main` before the log, mutex and COM setup, trims its working set and waits on the process handle +
  that event. Hang = `IsHungAppWindow` on the message window in two 30 s samples in a row (> 30 s without pumping);
  this replaces a heartbeat event because a heartbeat would wake the idle main process. Abnormal exit (non-zero
  code, not during OS shutdown) or hang -> crash report + `exits.txt` counter (`crash::note`, 3 in 120 s writes
  `crash\safe-next`, consumed by the next start) + task dialog; a hang is counted and killed only if still hung when
  the dialog is answered (or on Restart). The panic hook writes the report first, and the
  watchdog reuses its first line as the reason. `islet.manifest` (embedded by `build.rs`) selects Common Controls v6;
  `TaskDialogIndirect` is loaded at run time (System32 only) so a manifest problem can never stop the exe from starting.
- Explorer restart: `TaskbarCreated` re-adds the tray icon and re-registers the AppBar every time; when the taskbar's
  process id changed (a real restart) the island windows are rebuilt, a notice shows and
  `Event::ShellRestarted { repeated }` fires (`repeated` = second restart within 2 minutes). The shell styler must
  suspend itself on `repeated` while attached and ask via `crash::ask`.
- Safe mode: the island shows a "Safe mode" badge (resting pill without an activity, and left of the tabs in the
  card); the settings window shows its banner. Features that are risky or optional per "Crash safety" check
  `ctx.settings().runtime.safe_mode` themselves (taskbar, Alt+Tab, Start, hotkeys, wallpaper, web tab, styler...).

Debugging: `ISLET_TRACE=1` (alias `ADA_TRACE=1`) logs island state transitions, window rects, hover enter/leave
(with cursor and rect), open/close and why, tab/activity changes, trims and frame start/stop to
`%APPDATA%\Islet\islet.log`.

## Settings

`settings/mod.rs` holds the FULL schema up front (every option from the feature inventory below), grouped into
sub-structs: general, accessibility, appearance, island, huds, taskbar, panels, widgets, wallpaper, calls,
streaming, gaming, agents, tools, keys. File: `%APPDATA%\Islet\settings.json`, written atomically
(tmp + rename, previous kept as `.bak`). The settings UI talks to Rust over WebView2 messages:
`{op:"get"}` -> full JSON, `{op:"set", path:"appearance.surface", value:"liquid_glass"}`,
`{op:"action", name:"agents.connect", arg:"claude"}`; Rust pushes `{op:"changed", settings}` back.
Feature code reacts to `Event::SettingsChanged(paths)`.

## Island behaviour (baseline)

- Shapes: Island (floating pill, gap from top edge, default 6 px) and Notch (hangs from the edge, concave top
  corners). Position: left / center / right along the top, or left side / right side (vertical, opens sideways).
- States: Resting pill (~212x36 at 100%) -> Hud (wider pill, 1.5 s) -> Notice (taller, N seconds) -> Card (open).
  All transitions are spring-animated in one continuous shape morph. Size / open size / corner roundness scale it.
- Opens on hover after `open_delay_ms` (default 150), longer over browser tabs / fullscreen games.
  Closes when the pointer leaves. Clicks outside the drawn shape fall through to the window below
  (the window is resized to the shape's bounding box each frame; never a big transparent click-eater).
- Slim strip under maximized windows: collapses to a thin line, opens on hover.
- Hide in fullscreen / gamer strip (FPS, CPU, GPU, RAM, net, clock) in fullscreen games.
- Hidden from captures option (`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`).
- Card tabs: Music, Web, Notifications, Files (shelf), Clipboard, Widgets, Controls, Launcher, Deck, Calls, Agents,
  Settings gear. "Opens on last tab" or "Music".

## Feature inventory

General: language (21 languages, auto), run at startup, slim strip, open-on (last tab / music), CPU rendering fallback.
Accessibility: text size, higher contrast, reduce motion (all three "same as Windows"/on/off), keep notices longer.
Appearance: shape, distance from top, resting shows (nothing/time/date/weather/time+weather/battery/cpu+temp/
next event/pet), pet (cat/dog/bunny, animated pixel pet), size, open size, motion (fluid/balanced/saver),
visualizer (pixels/bars, from WASAPI loopback FFT), font, corners, surface (black, pure black, pure white, graphite,
glass, acrylic, rosé, lavender, peach, sakura, candy glass), accent colour, music card background (album colours /
plain), progress bar style (wave, pixels, comet, song shape, simple, hearts). Live preview in settings.
Island: position, edge margin, height on side, monitor (main/every/specific), hidden until hover, open delay,
reverse scrolling, animation speed; HUDs: volume (replace Windows flyout), brightness (DDC/CI + WMI), battery,
bluetooth, lock keys; live activities: downloads folder watcher, sensor/privacy indicator (mic/camera/screen in
use, ignore list); now playing: lyrics (LRCLIB), song title in pill, music source filter; battery time left;
hide from captures; glass in captures.
Taskbar: own taskbar (notch/island style, bottom/left/right, every screen, per-screen apps, hide over maximized,
window previews (DWM thumbnails), own Start menu, Win+number, dock magnification effect + size), custom Alt+Tab
(ring / fan / flip 3D), tray icons, hide Windows taskbar.
Panels: mirror notifications (UserNotificationListener), notification time, notifications tab (last 24),
clock times; files shelf (drag in/out), captures to shelf, send to phone (LAN HTTP + QR, upload from phone),
copied text on phone; clipboard history (DPAPI-encrypted, pins, skip password managers, cards/list, count, hours);
controls panel; web tab (WebView2 drawer, pinned sites, extensions); PC deck (phone as trackpad/remote);
launcher (screenshot, snip, screen recording with mic + PC sound, six app slots).
Widgets: day clock on desktop (styles, colour wheel), island widgets (today/calendar ICS, focus timer, weather
(Open-Meteo), system stats, clock + world clocks, to-do, photos, batteries, day clock, analog clock, plain weather,
note, countdown, calculator, currency (ECB), website check, ping, play time, screen time, air quality, sun & moon,
progress, music cover, spinning record), desktop widgets (drag off the island, lock), reminders (natural-language,
sound), ticker (stocks/crypto, alerts), units (MB/s vs Mbps, °C/°F, 12/24h).
Wallpaper: live video wallpaper behind desktop icons (Media Foundation, GPU decode, pause when hidden),
hue/saturation/brightness/contrast.
Calls: call timer + mic mute, mic HUD, call tab (camera mirror preview), meeting clock.
Streaming: OBS WebSocket v5 (record/stream toggles, status), Twitch/YouTube chat overlay.
Gaming: hide in fullscreen, gamer overlay strip (FPS via ETW/PresentMon-style DXGI present events, CPU, GPU, RAM,
net up/down, clock, usage bars, background), per-app rules.
AI agents: show agent sessions on the island (what it's doing, needs-you notice, done notice, agents tab, click
to focus terminal). Connectors: Claude Code (HTTP hooks in ~/.claude/settings.json), Codex (~/.codex/hooks.json),
Gemini CLI / Antigravity, Hermes, **T3 Code**, plus more (Cursor CLI, OpenCode, Aider, GitHub Copilot CLI,
Qwen Code...) where they expose hooks; custom agents via a generic HTTP endpoint. Connect = add only our entries
(backup first), Disconnect = remove exactly our entries. Never touch other tools' entries.
Tools: export-folder watcher (render progress), night-light warning for colour apps, media info on drop,
colour picker, notify endpoint (`http://127.0.0.1:<port>/notify`, `/tile`, `/agent`; localhost only, browsers
refused via Origin check), CLI `--tile`, `--shelf`.
Keys: global hotkeys (toggle card, play/pause, timer, hide, mic mute, OBS record/stream, next audio output, power
mode, colour pick, screenshot, screen record, new reminder, stream chat, launcher slots 1-6).
About: version, footprint (RAM/CPU), log export.

### Our additions
- **Liquid Glass** surface: clear glass: live backdrop (Windows.Graphics.Capture of the monitor with our windows
  excluded), light blur, lensing along the rim (a slab with a circular bevel, almost a third of the height on pills
  and at most 22 DIPs on cards, refracted by its normal), a caustic line inside the rim coloured by the backdrop, a
  slight chromatic fringe where the rim bends hardest, a crisp rim light that leans toward the pointer, a soft
  inner shade along the bottom, brightness that adapts to the backdrop (over bright content the glass turns light
  with dark text, animated), a shadow that deepens over busy content; a translucent static slab with the same rim,
  caustic and shade when capture is unavailable. The bar uses the same material. The settings window cannot bend
  what is behind it (Windows draws its backdrop), so its glass option gets the lit rim and bottom shade only.
  `cargo test glass_preview -- --ignored` renders it offscreen, `glass_cost` times a frame.
- **OLED mode**: pure #000 surface, no grey fills (outlines instead), dimmed static text, periodic 1-2 px pixel
  shift of the content to prevent burn-in (the shape stays put), optional auto-dim after idle.
- Dock magnification animation on the taskbar (cosine falloff, springy), icon bounce on launch.
- T3 Code + more agent connectors (see AI agents).

## Feature details


- **Footprint target:** < 13 MB working set in Task Manager and 0% CPU at idle.
- **Tray menu:** New reminder…, Start focus timer, Switch audio output, Power mode: <current> (click cycles),
  Connect OBS…, ✓ Run at startup, ✓ Slim strip under maximized windows, Hide in fullscreen, ✓ Gamer overlay,
  ✓ Show volume in the island, (separator) Getting started…, Take the tour, (separator) Support Islet ♥, Star on GitHub, (separator)
  Settings…, Quit. The two links open in the default browser (`links.rs`, a fixed list); Islet sends nothing.
- **Card tab bar** (icons only, centered at the top of the card, active tab = small square dot under the icon,
  a thin divider before the gear): Music, Web, Notifications, Chat (stream chat), Agents (`>_`), Files, Clipboard,
  Widgets, Controls (sliders), Launcher (dots), Deck (phone), Calls (headphones) | Settings. Disabled tabs hidden.
  Palette button at the card's top-right toggles music background (album colours / plain).
- **Music card:** large rounded artwork (~112 px) with the source app's icon as a badge on its bottom-right corner,
  title bold, artist in the accent colour (or album colour), big prev / play-pause / next glyphs on the right,
  progress bar full width (styles: wave that ripples while playing and flattens when paused, pixels, comet, song
  shape, simple, hearts) with a vertical thumb, elapsed (left) and remaining "-1:24" (right) in a monospace font,
  volume icon + slider centered under it. Album-colour background = soft blurred streaks of the cover's palette.
  Scrubbing by click/drag on the bar.
  Titles too long for the space scroll as a smooth marquee (pause at ends), not just ellipsis. The privacy
  indicator dot works exactly like Apple's: orange = microphone in use, green = camera in use (green wins when
  camera and mic are both on), purple = screen capture/recording. Shown on the resting pill too (small dot at its edge)
  and the hover tooltip names the app(s) using it. In the open card it sits at the top-left, left of the tabs.
- **Wave progress (default style) is alive:** the played part is a sine wave that travels along the bar like a
  slithering snake (phase scrolls continuously, ~1 wavelength per second, amplitude ~3 px at 100%), drawn as a smooth
  anti-aliased path with round caps; on pause the amplitude springs down to a flat line, on play it springs back.
  The unplayed part stays a thin flat line; the thumb is a short vertical bar. Runs at full refresh rate while the card
  is open; stops (zero frames) when the card closes.
- **Sliders must be easy to hit (volume, brightness, progress/scrub, every slider we draw):** a round thumb (knob,
  ~12 px, grows to ~16 px on hover/drag with a spring) instead of a bare line end; the hit area is at least 28 px tall
  (and extends past both ends by the thumb radius) even though the track is thin; click anywhere on the track jumps
  there, press-and-drag scrubs with pointer capture (keeps working when the pointer leaves the bar or the card), wheel
  over it adjusts in small steps, arrow keys when focused; hover shows the value (e.g. "64%" or "1:23") in a small
  tooltip above the thumb. The volume slider updates the system volume live while dragging.
- **Resting pill while music plays:** artwork thumbnail left, visualizer (pixel or bar columns) right.
  The visualizer is live, driven by the real audio (WASAPI loopback on the default render endpoint, FFT into 4-5
  log-spaced bands), each bar rising and falling smoothly (fast attack, slower spring decay), never a canned loop.
  When playback pauses the bars settle to a low idle row and the capture stops (no audio thread while paused).
- **Lyrics drawer** (optional, LRCLIB): blurred cover behind, synced lines scroll, sung line large and coloured,
  click a line to seek. Skip music videos.
- **Taskbar:** inverted notch along the bottom (concave outer corners) or floating pill; Start, pinned + running apps
  (running = small dot, focused = wider line), divider, now-playing artwork + pause, timer, Wi-Fi/volume, clock+date,
  notification bell; window preview popup on hover (DWM thumbnail, title, close X); dock magnification.
- **Agents tab:** status chips "● N needs you / ● N working / ● N done", pager "1-3 of 4", Clear. Rows: agent icon tile
  with badge (! needs you, ✓ done), session title, status line (amber "Allow Bash?" with bell, green "✓ Finished just
  now", "✎ Editing <file>"), elapsed time, project folder; working rows get a thin progress line. Click = focus terminal.
  Pill shows the most urgent agent. Needs-you → notice + optional sound.
- **PC Deck:** opt-in; HTTPS (self-signed cert, phone accepts once) on the LAN, QR pairing, each phone approved on the
  PC. Phone web app (PWA, add to home screen) tabs: Now (art, scrub, play/skip, volume), Pad (trackpad + keyboard,
  click/scroll/drag), Apps (launch PC apps), Modes (games / slides / movies key sets), PC (lock, sleep, shut down).
  Uses SendInput. Firewall: private networks only.
- **Send to phone / receive:** drop file on the notch → shelf → QR → phone browser downloads it; phone can upload
  photos/files/text to Downloads\Islet and the shelf. No account, LAN only.
- **Mic mute key** mutes the default capture endpoint in Windows (all apps). Call timer while any app uses the mic
  (CapabilityAccessManager ConsentStore LastUsedTimeStop==0 or audio session enumeration on capture endpoints).
- **FPS** from Windows frame events (ETW DXGI/DxgKrnl present events, PresentMon-style), nothing injected; needs a
  one-time permission (user in "Performance Log Users", elevated helper, ask once).
- **Controls tab:** Wi-Fi, Bluetooth (Windows.Devices.Radios; Wi-Fi also wlanapi), night light, do not disturb, mute,
  power mode; a click acts in place, right click or long press opens Settings, unavailable tiles say why;
  brightness (WMI, DDC/CI, SDR content brightness on HDR displays) + volume sliders.
- **Reminders and timers** show over fullscreen games (borderless/windowed).
- **Hidden until hover:** nothing drawn until the pointer rests on the top edge where the island would be.

## Performance budget (hard requirements, measured every phase)

Measured with `tools/footprint.ps1` (120 s sample: CPU %, private working set, GPU engine utilisation via the
`GPU Engine` perf counters, handle/thread counts) on the release build, settings window closed, nothing playing.

| Metric (idle, resting pill)              | Budget            |
|------------------------------------------|-------------------|
| CPU                                      | 0.0 % (no wakeups faster than 1/s; ideally none) |
| GPU                                      | 0.0 % (no Present while static) |
| Memory (Task Manager "Memory" = private WS)| ≤ 12 MB          |
| Threads                                  | ≤ 8               |
| Card open + animating                    | ≤ 1 frame of work per vsync, < 2 ms CPU/frame, 60 fps cap on battery |
| Music playing, card closed (visualizer)  | ≤ 1 % CPU at 60 fps (smooth, interpolated between FFT frames) |
| Settings window open → closed            | memory returns to idle budget within 5 s |
| Startup to pill on screen                | < 150 ms          |
| Release exe                              | < 3 MB            |

Rules that follow from it:
- Event-driven everything: WinRT/COM change events, `RegisterDeviceNotification`, `ReadDirectoryChangesW`,
  `SetWinEventHook`, `WM_POWERBROADCAST`… never polling loops. Unavoidable polling (e.g. sys stats) runs ONLY while
  its UI is visible, at ≤ 1 Hz, and stops when hidden.
- One shared D3D11 device / D2D device / DWrite factory for all windows. Swapchains sized to need, buffers resized
  down when resting. Cache text layouts and geometries; zero heap allocations per frame in steady animation.
- Heavy/optional subsystems are lazy and unloaded when unused: WebView2 (settings, web tab), Windows.Graphics.Capture
  (liquid glass only while visible), Media Foundation, HTTP server sockets (only when a feature needs them), ETW.
- Background threads are created on demand and exit when their feature turns off; no thread pools idling.
- After big transient work (settings closed, card closed for 30 s) call `SetProcessWorkingSetSizeEx(-1,-1)` and trim
  D2D/DWrite caches; release album-art and thumbnail bitmaps not on screen.
- Release profile: lto="fat", codegen-units=1, panic="abort", opt-level="s" (smaller, frame math measured
  no slower), strip. Avoid heavy crates (no tokio, no
  reqwest; use WinHTTP / `windows` HTTP APIs or a tiny blocking client on a short-lived thread).
- Every phase ends with a footprint run; a regression over budget blocks the merge.

## Quality floor (never traded for the budget above)

Savings come from doing NOTHING while nothing changes, never from degrading what the user sees.
- Animations run at the monitor's full refresh rate (60/120/144/165/240 Hz) while moving ("Fluid", the default
  on AC power). Capping to 60 fps only on battery ("Balanced") or when the user picks "Battery saver".
- Springs are physically smooth (no stepping, no frame skipping, dt-correct); morphs never pop or flicker; no
  1-frame clipping when the window is resized during a morph.
- Text: per-monitor DPI v2, crisp DirectWrite rendering (ClearType-quality grayscale on transparent surfaces),
  tabular digits for times, correct font fallback for all 21 languages (CJK, Arabic RTL, Devanagari, Thai).
- Images: album art and thumbnails decoded at the exact displayed pixel size with high-quality (Fant/cubic)
  scaling; HDR/wide-gamut safe (no washed-out colours on HDR desktops).
- Liquid Glass: real-time backdrop at full resolution under the shape, proper gaussian blur + refraction +
  specular, updated every frame while visible (it is the visible content), paused when hidden or static desktop.
- Anti-aliased geometry everywhere (pill, notch curves, icons); icons are vector (font glyphs or path geometry).
- A frame that is drawn is drawn completely and correctly; performance work that shows any artifact is rejected.

## Design language (applies to every surface we draw)

Islet must belong on Windows 11 and feel like a refined, more fluid version of it, never like a different OS
bolted on (no macOS traffic lights, no iOS-style toggles/fonts/blur clichés, no Android material ripples).
- Type: Segoe UI Variable (Display for large numbers/titles, Text for body), Segoe Fluent Icons for glyphs;
  optional user font choice applies on top. Sizes and weights follow the Windows 11 type ramp.
- Shape: Windows 11 radii for panels/flyouts (8 px windows, 4 px controls); the island/pill/notch keep their own
  continuous (squircle) curves. That is our signature element.
- Colour: follows the Windows accent colour and light/dark mode by default (user accent overrides); surfaces use
  Mica/Acrylic-like materials or our island surfaces (Black, Pure black/OLED, Liquid Glass…); 1 px subtle stroke
  on panels like Windows 11 flyouts; focus rectangles for keyboard navigation.
- Motion: Windows-like entrance (slide + fade from the anchor, ~250 ms, decelerate), but powered by our springs so it
  is smoother and interruptible. Respect "reduce motion".
- Controls: toggle switches, sliders, buttons, toggle tiles look and behave like Fluent (WinUI 3) controls, drawn by
  us in D2D (island/flyouts) or CSS (settings window), keyboard and screen-reader accessible (UI Automation).

## Shell styling: restyle Windows' own flyouts while Islet runs (instead of re-creating them)

We do NOT rebuild the notification center, calendar, quick settings, media flyout or toasts. We restyle Windows'
own ones, live and temporarily, so they match Islet's surface (Black, Pure black/OLED, Graphite, tinted, Acrylic,
glass-like transparency) and accent, and they return to stock the moment Islet exits.

Mechanism (no API hooking, no binary patching):
- Windows 11 shell flyouts are XAML hosted in `ShellExperienceHost.exe` (notification center, calendar, quick
  settings, media, toasts) and `StartMenuExperienceHost.exe` (Start). Islet attaches a small "styler" DLL
  (`islet_styler.dll`, separate cdylib crate in `styler/`) with the documented XAML Diagnostics entry point
  `InitializeXamlDiagnosticsEx` (same integrity level, no admin). The DLL receives the live visual tree
  (`IVisualTreeService3` / `IXamlDiagnostics`) and sets properties: Background/BorderBrush (solid, acrylic, transparent
  + tint), CornerRadius, FontFamily, accent brushes, padding. They are matched by element type and `x:Name`, with graceful
  no-op when an element is missing (Windows updates rename things).
- Every change is recorded (element weak ref + original value) and reverted on: Islet exit, setting turned off,
  surface change, and (critically) if Islet crashes: the DLL holds a handle to Islet's process and reverts itself
  and unloads when that handle signals. Never leave the shell modified after Islet is gone.
- The styler must never crash the shell: all code behind catch-all error handling, no panics across FFI
  (`panic = "abort"` is NOT acceptable inside the DLL; use catch_unwind), no blocking the XAML UI thread.
- Settings → Appearance: "Style Windows panels to match Islet" (on/off) + per-panel toggles (notification center,
  calendar, quick settings, media flyout, toasts, Start). Default on for notification center/calendar/quick settings.
- Windows 10: flyouts there are not XAML-diagnosable in the same way, so the feature is hidden on Windows 10.
- Known risks to handle and surface in the UI: antivirus heuristics may flag the attach (document it, sign releases),
  new Windows builds may change element names (styler logs unmatched selectors; selectors live in a data table
  `styler/selectors.json` so they can be updated without code changes).
- Islet's own HUDs (volume, brightness, mic, battery…) still render in the island. They replace the Windows
  volume/brightness pop-up above the taskbar, which is hidden while Islet runs and restored on exit.
- With Islet's own taskbar on, its bell/clock/tray buttons open these (restyled) Windows flyouts via the shell's own
  commands (e.g. `Win+N`, `Win+A` equivalents through `IApplicationActivationManager`/shell URIs), not our copies.

## The island never steals clicks (top-priority behaviour)

Problem to avoid: a pill at the top centre sits exactly where browser tabs, title bars and window buttons live.
Rules:
- The **resting pill, slim strip, HUDs and notices are click-through** (`WS_EX_TRANSPARENT | WS_EX_LAYERED` style
  toggled on the window): every click goes to the window underneath (browser tab, title bar, caption buttons). The
  island only becomes interactive once the card is OPEN.
- Hover intent is detected without taking input: while the pill is click-through we register Raw Input for the mouse
  (`RegisterRawInputDevices` with `RIDEV_INPUTSINK` on our message window, no low-level hooks) only when the cursor is
  near the top edge region, compare `GetCursorPos` against the pill rect, and open only when the pointer RESTS there:
  inside the rect for `open_delay_ms` with low velocity and **no mouse button pressed**. Any button press cancels the
  pending open (the user was clicking a tab). Over a maximized window / browser the delay is longer (+200 ms).
  When the pointer leaves the top band, unregister raw input (idle = no input processing at all).
- Under a maximized window the pill shrinks to the **slim strip** (≈ 4 px tall line flush with the top edge, same
  width), so it hides almost nothing of the tab row; resting on it opens the card as above.
- The open card is interactive; moving away closes it immediately and the window returns to click-through. Clicking
  outside the card closes it and the click still reaches the window underneath.
- Never activate/steal focus (`WS_EX_NOACTIVATE`, `MA_NOACTIVATE`); typing into the browser continues while the card
  is open unless the user clicks into a text field inside the card.
- Optional per-app rule: "hide over this app" (e.g. a browser) for people who want the area fully clear.

## Settings window navigation order (fixed, NOT alphabetical)

General, Accessibility, Appearance, Island, Taskbar, Panels, Widgets, Wallpaper, Calls, Streaming, Gaming,
AI agents, Tools, Keys, About. This order holds in every language (translations change labels, never the order).
A search box above the list filters settings across all pages.

## Names and trademarks

- Never use "Dynamic Island", "Liquid Glass", "iPhone", "macOS" or other companies' product names as feature names
  in the UI, docs or store listing. Our names: the island / notch, "Glass" surface (internal code name
  `LiquidGlass` is fine), "OLED black".
- Supported-app names (Claude Code, Codex, Spotify, OBS Studio, Twitch, YouTube…) may be named factually to say we
  integrate with them, without their logos except icons Windows itself provides for installed apps.

## Layout modes (Settings → Island → "Layout")

The island always stays at the top centre. Two modes decide how it shares the top of the screen with windows:

1. **Bar mode** (desktop like a menu-bar OS, but Windows-styled): Islet reserves a full-width top bar
   (`SHAppBarMessage` ABE_TOP AppBar, height = pill height + gap, ~32-42 px at 100%) so maximized windows start BELOW
   it and nothing is ever covered. The island sits in the centre of the bar. Left side: the focused app's icon + name
   and its menu items (read via UI Automation from the app's menu bar when it has a standard one; click opens that
   menu in the app; apps without one show just the name). Right side: status items (privacy dot, Wi-Fi, volume,
   battery, clock) that open the restyled Windows flyouts. Usually paired with Islet's taskbar/dock at the bottom.
   The bar takes the selected surface (Black / OLED / Glass…). Fullscreen games/videos hide it (AppBar autohide rules).
2. **Floating mode**: no reserved space; the island floats over windows and never steals clicks (see "The island
   never steals clicks"). Sub-option "When a window is under it": *Pass clicks through* (default) or *Make way*
   (pill slides up + fades when the pointer approaches fast or a button is pressed near it, returns when the pointer
   leaves; resting slowly still opens the card). Slim strip under maximized windows applies here.

## Camera mirror from the island

A mirror (front camera preview) reachable straight from the island: a camera button in the card's tab bar row and
an optional hotkey; it opens a mirror view inside the card (rounded, flipped horizontally, aspect-fill, optional
brightness boost "ring light" that brightens the card border). Media Foundation capture (`IMFSourceReader`, GPU
surfaces when available) → D2D bitmap per frame at the camera's native rate. The camera is opened only while the
mirror is visible and released the instant it closes (the green privacy dot shows while it runs, including ours).
Camera picker when several exist. Same component is reused by the Calls tab.

## Crash safety, watchdog and safe mode

- **Watchdog:** `islet.exe` starts a tiny companion process (`islet.exe --watchdog`, no GPU, no COM, < 2 MB) that
  waits on the main process handle. If the main process exits abnormally (non-zero exit, unhandled exception,
  hang > 30 s detected with `IsHungAppWindow`), the watchdog shows a native dialog (TaskDialogIndirect, Windows
  style): "Islet stopped unexpectedly" + short reason, buttons **Restart**, **Safe mode**, **Close**, a "Show details"
  expander (exit code, reason, log file) and a link "Open log". Normal Quit tells the watchdog first, so no dialog.
- **Explorer / shell crash:** Islet listens for the `TaskbarCreated` broadcast and `explorer.exe` exits. When
  Explorer crashes or restarts, Islet re-attaches everything (AppBar, tray icon, taskbar, styler) automatically and
  shows a small notice on the island. If Explorer crashes twice within 2 minutes while the shell styler is attached,
  the styler is suspended and a dialog offers **Restart Explorer**, **Keep styling off**, **Restart Islet in safe mode**.
- **Crash loop:** 3 abnormal exits within 2 minutes → the next start is safe mode automatically (with a notice).
- **Safe mode** (`islet.exe --safe`): starts Islet with everything risky or optional OFF for that session only:
  shell styler not attached, Glass capture off (Black surface), CPU (WARP) rendering, own taskbar / Alt+Tab / Start off,
  Bar-mode AppBar off, hotkeys and hooks off, live wallpaper off, web tab/WebView2 off, HTTP/phone servers off,
  agent connectors untouched. The island shows a "Safe mode" badge; the settings window opens with a banner
  "Islet started in safe mode. Turn features back on one by one, or restart normally". Settings saved in safe
  mode are kept; the safe-mode overrides are never written to settings.json.
- Logs: the panic hook and the watchdog write the reason + last 200 log lines to `%APPDATA%\Islet\crash\<time>.txt`.

## Anti-cheat safety (Vanguard, Easy Anti-Cheat, BattlEye, FACEIT, Ricochet…): hard rules

Islet must be completely passive towards games. The gamer strip / FPS overlay and everything else obey:
- **Never touch a game process:** no DLL injection, no hooking (no Present/DirectX/Vulkan hooks), no
  `OpenProcess` with VM_READ/VM_WRITE/CREATE_THREAD/DUP_HANDLE on any process except our own and the two shell hosts
  the styler attaches to. For names/paths/play time use `PROCESS_QUERY_LIMITED_INFORMATION` only.
- **FPS comes from ETW** (Microsoft-Windows-DxgKrnl + Microsoft-Windows-DXGI present events, the PresentMon method),
  a passive system trace that runs in our own process; the game is never opened or modified.
- **Overlay = our own separate window** (topmost, layered, click-through, `WS_EX_NOACTIVATE`), composited by DWM
  above a borderless/windowed game. Never a child of, or parented to, the game window; never `SetWindowLong` on game
  windows. In exclusive fullscreen nothing is drawn (we do not try to force it).
- **No global hooks:** never `SetWindowsHookEx` with global WH_* hooks (they load our code into every GUI process,
  including games). No `WH_KEYBOARD_LL`/`WH_MOUSE_LL` either; use `RegisterHotKey` and Raw Input.
  `SetWinEventHook` only with `WINEVENT_OUTOFCONTEXT`. No `SendInput` into games except PC Deck when the user
  explicitly drives it.
- **Styler allow-list:** the XAML styler attaches ONLY to `ShellExperienceHost.exe` and `StartMenuExperienceHost.exe`
  (verified by full path under `C:\Windows\SystemApps\`), never to anything else.
- **While a game is in front** (fullscreen or a known game exe / `IsUserAnInteractiveGame`-style detection): Glass
  backdrop capture is paused (no Windows.Graphics.Capture of the game), no screen capture/OCR of any kind, the
  styler stays idle, and only the strip + reminders draw.
- **No kernel components, no drivers, no unsigned helper binaries**; ship signed releases so anti-cheat and AV
  reputation systems see a known publisher.
- Document in the README: no tool can guarantee no ban, but Islet uses the same passive approach as Windows' own Game
  Bar and PresentMon, and never interacts with game processes.

## Fullscreen behaviour (default)

"Fullscreen" = the foreground window covers the entire monitor rect (incl. the taskbar area), however it got there:
F11 in any app, borderless-fullscreen windows, exclusive fullscreen, presentation mode, fullscreen video players.
(Merely maximized windows are NOT fullscreen; they get the slim strip.) Each such window is a game or not:
- **Fullscreen non-game** (any app that is not a game): the island hides. Only a
  **handle** remains: a short rounded bar (~4 px × ~120 px at 100%, semi-transparent, auto-contrast against the content
  below, dims further after 3 s idle) at the top centre. Clicking the handle (or resting on it for the open delay)
  opens the card directly with the normal morph; leaving closes it back to the handle. The handle is the ONLY part
  that takes clicks in this state; everything else passes through.
- **Fullscreen game** (DirectX/Vulkan swapchain owner detected via ETW present events + the game list + per-app
  rules): the island hides and the **FPS strip** (gamer overlay) shows instead, click-through, following the
  anti-cheat rules. Resting on the strip opens the card as usual (borderless/windowed games).
- Settings → Gaming / Island let the user change each: Fullscreen apps → *Handle* (default) / *Hide completely* /
  *Keep island*; Fullscreen games → *FPS strip* (default) / *Hide* / *Keep island*. Per-app rules override both.
