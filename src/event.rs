//! Cross-module events. Service threads produce them through [`Sender`]; the UI thread dispatches them
//! to the island and every `Feature` (see `app.rs`). Add new variants here when a payload is shared by
//! several modules; one-off payloads can ride on `Event::Custom`.

#![allow(dead_code)] // the event contract: variants/fields are produced and consumed by feature modules

use std::sync::{Arc, mpsc};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the hidden message window so a blocked `GetMessageW` wakes up and drains the channel.
pub const WM_APP_WAKE: u32 = WM_APP + 1;

#[derive(Debug, Clone)]
pub enum Event {
    /// No payload; only wakes the loop.
    Wake,
    /// A named timer set with `ctx.timers.set(name, ..)` fired.
    Timer(&'static str),
    /// Settings paths (`"appearance.surface"`) that changed. Already saved/scheduled for save.
    SettingsChanged(Vec<String>),
    /// Current media session; `None` when nothing is playing anywhere.
    Media(Option<MediaState>),
    /// Default output endpoint volume. `initial` is the first reading after (re)binding a device.
    Volume { level: f32, muted: bool, initial: bool },
    /// Something to say on the island (notification mirror, script, agent, reminder...).
    Notice(Notice),
    Agent(AgentEvent),
    /// User intent from hotkeys, tray, menus or the settings UI.
    Action(Action),
    /// Raw JSON message from the settings WebView (`{op:"get"|"set"|"action"}`).
    Ipc(String),
    /// argv forwarded by a second `islet.exe` launch (`--settings`, `--tile ...`, `--shelf <file>`).
    Argv(Vec<String>),
    /// A fullscreen game came to the front (true, exe) or left it (false, exe). The island is already
    /// hidden/shown per `island.fullscreen_games`; the gamer strip feature shows itself on this.
    GameFullscreen(bool, String),
    /// Explorer restarted (a new taskbar process; tray, AppBar and island windows are already re-attached).
    /// `repeated` = the second restart within 2 minutes: the shell styler, if attached, suspends itself and
    /// asks with `crash::ask` (Restart Explorer / Keep styling off / Restart Islet in safe mode).
    ShellRestarted { repeated: bool },
    /// Input on a feature-owned `window::Window`; filter on `owner`.
    Window(crate::window::WindowInput),
    /// A system message that reached the hidden message window (`ctx.hwnd`): WM_HOTKEY (RegisterHotKey on
    /// `ctx.hwnd`), WM_CLIPBOARDUPDATE, WM_POWERBROADCAST, WM_DEVICECHANGE, WM_WTSSESSION_CHANGE and
    /// registered messages (>= 0xC000). `lparam` pointers are dead by now: `data` holds a copy of what it
    /// pointed to for WM_POWERBROADCAST / PBT_POWERSETTINGCHANGE (POWERBROADCAST_SETTING) and WM_DEVICECHANGE
    /// DBT_* events (the DEV_BROADCAST_* struct); empty otherwise.
    WinMsg { msg: u32, wparam: usize, lparam: isize, data: Vec<u8> },
    /// The GPU device was re-created (`ctx.gpu.generation` changed): feature windows call
    /// `window.surface.rebuild(&ctx.gpu)` and drop cached GPU resources. Report a device loss seen while
    /// drawing a feature window with `ctx.device_lost()`.
    GpuReset,
    Custom(&'static str, serde_json::Value),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    ToggleCard,
    OpenCard,
    CloseCard,
    OpenSettings,
    ToggleHidden,
    Quit,
    PlayPause,
    NextTrack,
    PrevTrack,
    MicMute,
    TimerToggle,
    ObsRecord,
    ObsStream,
    NextAudioOutput,
    PowerMode,
    ColorPick,
    Screenshot,
    ScreenRecord,
    NewReminder,
    StreamChat,
    /// Launcher slot 1..=6.
    Launcher(u8),
    /// Quit and start again (true = safe mode). Also `{op:"action", name:"restart", arg:"safe"|""}`.
    Restart(bool),
    /// `{op:"action", name, arg}` from the settings UI, e.g. `("agents.connect", "claude")`.
    Ipc(String, serde_json::Value),
}

#[derive(Debug, Clone)]
pub struct MediaState {
    /// AppUserModelId of the source app (`Spotify.exe`, `...!App`).
    pub app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    pub can_prev: bool,
    pub can_next: bool,
    /// Seconds at `sampled`.
    pub position: f64,
    pub duration: f64,
    pub sampled: Instant,
    pub art: Option<Arc<Art>>,
    /// The source app's icon (shell icon of the AUMID / exe), for the badge on the artwork.
    pub icon: Option<Arc<Art>>,
}

impl MediaState {
    /// Position extrapolated to now while playing.
    pub fn position_now(&self) -> f64 {
        let p = if self.playing { self.position + self.sampled.elapsed().as_secs_f64() } else { self.position };
        if self.duration > 0.0 { p.clamp(0.0, self.duration) } else { p.max(0.0) }
    }

    /// Equality ignoring the sampling instant (used to suppress duplicate events).
    pub fn same(&self, o: &MediaState) -> bool {
        self.app == o.app
            && self.title == o.title
            && self.artist == o.artist
            && self.album == o.album
            && self.playing == o.playing
            && self.can_prev == o.can_prev
            && self.can_next == o.can_next
            && (self.position - o.position).abs() < 0.5
            && (self.duration - o.duration).abs() < 0.5
            && self.art.as_ref().map(|a| a.key) == o.art.as_ref().map(|a| a.key)
            && self.icon.as_ref().map(|a| a.key) == o.icon.as_ref().map(|a| a.key)
    }
}

/// Decoded album art: premultiplied BGRA, top-down rows of `w * 4` bytes.
#[derive(Debug)]
pub struct Art {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    /// Changes whenever the picture changes (cache key for GPU bitmaps).
    pub key: u64,
    /// Average colour (r, g, b), for album-colour backgrounds.
    pub avg: [u8; 3],
}

#[derive(Debug, Clone, Default)]
pub struct Notice {
    /// Same id replaces a queued/visible notice instead of stacking.
    pub id: String,
    /// Segoe Fluent Icons glyph.
    pub icon: char,
    pub title: String,
    pub body: String,
    /// How long it stays on the closed island (doubled by "keep notices longer").
    pub ms: u32,
    /// Tab to open when the notice is clicked / hovered open.
    pub tab: Option<&'static str>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentEvent {
    /// Connector id: "claude", "codex", "t3", "gemini", custom name...
    pub agent: String,
    pub session: String,
    /// "start" | "prompt" | "tool" | "working" | "needs_input" | "done" | "end" (see `services::agents::payload`).
    pub kind: String,
    pub text: String,
    pub cwd: String,
    /// Tool in use ("Bash", "Edit", ...).
    pub tool: String,
    /// File being edited / command being run by `tool`.
    pub detail: String,
    /// Session title when the agent names it.
    pub title: String,
    /// Window to focus for this session (terminal, editor or host app; 0 = unknown) and its process.
    pub hwnd: isize,
    pub pid: u32,
    /// The app the agent runs inside when it is not a plain terminal ("t3"), "" otherwise.
    pub host: String,
}

/// Cloneable, `Send` handle for service threads: queues an event and wakes the UI thread.
#[derive(Clone)]
pub struct Sender {
    tx: mpsc::Sender<Event>,
    hwnd: isize,
}

impl Sender {
    pub fn new(tx: mpsc::Sender<Event>, hwnd: HWND) -> Self {
        Self { tx, hwnd: hwnd.0 as isize }
    }

    pub fn send(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_APP_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}
