//! The FULL settings schema (every option from the feature inventory), `%APPDATA%\Islet\settings.json`.
//! Every struct is `#[serde(default)]`, so old/partial files load. Saving is atomic (tmp + rename) and keeps
//! the previous file as `settings.json.bak`. The settings UI edits values with [`Settings::set_path`].
//!
//! Adding an option: add a field to the right section with its default. Choices are snake_case strings in
//! JSON (`"liquid_glass"`); the first variant of a `choice!` enum is its default.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

macro_rules! choice {
    ($(#[$m:meta])* $name:ident { $first:ident $(, $v:ident)* $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { #[default] $first $(, $v)* }
    };
}

macro_rules! section {
    ($(#[$m:meta])* $name:ident { $($(#[$fm:meta])* $field:ident : $ty:ty = $def:expr),* $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct $name { $($(#[$fm])* pub $field: $ty),* }
        impl Default for $name {
            fn default() -> Self { Self { $($field: $def.into()),* } }
        }
    };
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// ---- choices -------------------------------------------------------------------------------------------
choice!(/// "Same as Windows" / On / Off.
    Tri { System, On, Off });
choice!(OpenOn { LastTab, Music });
choice!(TextSize { System, Default, Large, Larger, Largest, ExtraLarge });
choice!(Shape { Island, Notch });
choice!(Resting { Pet, Nothing, Time, Date, Weather, TimeWeather, Battery, CpuTemp, NextEvent });
choice!(Pet { Cat, Dog, Bunny });
choice!(/// Fluid = full refresh rate, Balanced = 60 fps cap on battery, Saver = 60 fps cap always.
    Motion { Balanced, Fluid, Saver });
choice!(Visualizer { Pixels, Bars });
choice!(/// `System` = Segoe UI Variable; the rest are OFL fonts downloaded into assets/fonts/.
    Font { System, Geist, Inter, Roboto, NotoSans, Manrope, Nunito });
choice!(Surface { Black, PureBlack, PureWhite, Graphite, LiquidGlass, Acrylic, Rose, Lavender, Peach, Sakura, CandyGlass });
choice!(MusicBackground { AlbumColours, Plain });
choice!(ProgressStyle { Wave, Pixels, Comet, SongShape, Simple, Hearts });
choice!(Position { Center, Left, Right, LeftSide, RightSide });
choice!(AnimSpeed { Normal, Relaxed, Quick });
choice!(/// Floating = over windows, never steals clicks; Bar = reserved full-width top bar (AppBar).
    LayoutMode { Floating, Bar });
choice!(/// Floating mode, a window under the island: clicks pass through, or the pill also slides away.
    FloatingBehaviour { PassThrough, MakeWay });
choice!(/// Fullscreen non-game app in front: handle bar, nothing, or the normal island.
    FullscreenApps { Handle, Hide, Keep });
choice!(/// Fullscreen game in front: gamer strip (island hidden), nothing, or the normal island.
    FullscreenGames { Strip, Hide, Keep });
choice!(MusicFrom { Every, Only, AllBut });
choice!(TaskbarStyle { Notch, Island });
choice!(TaskbarPosition { Bottom, Left, Right });
choice!(AltTabStyle { Ring, Fan, Flip3d });
choice!(ClipboardLayout { Cards, List });
choice!(DayClockStyle { Classic, BigDate, StackedWords, Outline, MonoTime });
choice!(WeatherLook { Minimal, Colourful });
choice!(TimeFormat { System, Twelve, TwentyFour });
choice!(NetUnit { Bytes, Bits });
choice!(TempUnit { Celsius, Fahrenheit });
choice!(ReminderSound { UntilAnswer, Once, Off });
choice!(/// Desktop widgets: a normal window over the wallpaper, or on the wallpaper layer behind the icons.
    DesktopLayer { Normal, BehindIcons });
choice!(StripBackground { Black, Glass, None });

// ---- sections ------------------------------------------------------------------------------------------
section!(General {
    /// "auto" (Windows UI language) or a code from `i18n::LANGUAGES`.
    language: String = "auto",
    /// Mirrors HKCU\...\Run\Islet; the registry is the source of truth at startup.
    run_at_startup: bool = true,
    slim_strip: bool = true,
    open_on: OpenOn = OpenOn::LastTab,
    /// WARP (software) Direct3D device; takes effect on next start.
    cpu_rendering: bool = false,
    /// Look for a new release once a day (services/update.rs). Never installs without a click on Update.
    check_updates: bool = true,
    /// State: newest release found and not installed yet ("" = none); shows the Update tab and row.
    update_available: String = "",
    /// State: the release the user chose to skip (automatic checks stay quiet about it).
    skip_version: String = "",
    /// State: Unix seconds of the last update check.
    update_checked: u64 = 0u64,
});

section!(Accessibility {
    text_size: TextSize = TextSize::System,
    higher_contrast: Tri = Tri::System,
    reduce_motion: Tri = Tri::System,
    keep_notices_longer: bool = true,
});

section!(Appearance {
    shape: Shape = Shape::Island,
    /// Gap between the screen edge and the island (Island shape only), DIP.
    top_gap: f32 = 6.0f32,
    resting_shows: Resting = Resting::Pet,
    pet: Pet = Pet::Cat,
    /// Percent; scales pill, card and text together.
    size: f32 = 100.0f32,
    /// Percent; scales only the open card.
    open_size: f32 = 100.0f32,
    motion: Motion = Motion::Balanced,
    visualizer: Visualizer = Visualizer::Pixels,
    font: Font = Font::System,
    /// Percent: 0 = square-ish, 100 = fully round.
    corners: f32 = 100.0f32,
    surface: Surface = Surface::Black,
    /// "#RRGGBB", or "system" = the Windows accent colour.
    accent: String = "system",
    music_background: MusicBackground = MusicBackground::AlbumColours,
    progress_style: ProgressStyle = ProgressStyle::Wave,
    /// OLED (pure black): shift static content and the pill by 1-2 px periodically.
    oled_pixel_shift: bool = true,
    /// OLED: dim the island after this many idle minutes (0 = never).
    oled_auto_dim_min: u32 = 0u32,
    /// Glass surface: backdrop blur radius (DIP).
    glass_blur: f32 = 2.0f32,
    /// Glass surface: edge refraction, tint and rim highlight strength (percent).
    glass_refraction: f32 = 70.0f32,
    glass_tint: f32 = 40.0f32,
    glass_highlight: f32 = 70.0f32,
    /// Glass surface: chromatic fringe at the rim.
    glass_fringe: bool = true,
    /// With the Glass surface, the settings window is glass too (Windows 11 22H2+, transparency effects on).
    glass_settings: bool = true,
    /// Restyle Windows' own flyouts to match (Windows 11 only; reverted when Islet exits).
    style_panels: bool = true,
    style_notification_center: bool = true,
    style_calendar: bool = true,
    style_quick_settings: bool = true,
    style_media_flyout: bool = false,
    style_toasts: bool = false,
    style_start: bool = false,
});

section!(Island {
    layout_mode: LayoutMode = LayoutMode::Floating,
    floating_behaviour: FloatingBehaviour = FloatingBehaviour::PassThrough,
    fullscreen_apps: FullscreenApps = FullscreenApps::Handle,
    fullscreen_games: FullscreenGames = FullscreenGames::Strip,
    position: Position = Position::Center,
    /// Distance from the screen side for Left/Right positions, DIP.
    edge_margin: f32 = 24.0f32,
    /// Left/right side: vertical position in percent of the screen height.
    side_height: f32 = 50.0f32,
    /// "main", "every" or a monitor device name (`\\.\DISPLAY2`).
    monitor: String = "main",
    hidden_until_hover: bool = false,
    open_delay_ms: u32 = 150u32,
    reverse_scroll: bool = false,
    animation_speed: AnimSpeed = AnimSpeed::Normal,
    hide_from_captures: bool = false,
    glass_in_captures: bool = false,
    /// Remembered tab id for "opens on last tab".
    last_tab: String = "music",
    downloads: bool = true,
    sensor_indicator: bool = true,
    /// Privacy dot (mic orange / camera green / screen purple) also on the resting pill.
    privacy_dot_pill: bool = true,
    sensor_ignore: Vec<String> = Vec::<String>::new(),
    lyrics: bool = false,
    title_in_pill: bool = false,
    music_from: MusicFrom = MusicFrom::Every,
    music_apps: Vec<String> = Vec::<String>::new(),
    battery_time_left: bool = true,
});

section!(Huds {
    volume: bool = true,
    hide_windows_flyout: bool = true,
    brightness: bool = true,
    battery: bool = true,
    bluetooth: bool = true,
    lock_keys: bool = true,
});

section!(Taskbar {
    enabled: bool = false,
    style: TaskbarStyle = TaskbarStyle::Notch,
    position: TaskbarPosition = TaskbarPosition::Bottom,
    every_screen: bool = true,
    per_screen_apps: bool = true,
    /// Off by default: a taskbar that drops to a 2 px line over every maximized window hides the dock effect.
    hide_over_maximized: bool = false,
    previews: bool = true,
    start_menu: bool = true,
    win_number: bool = true,
    dock_effect: bool = true,
    /// Percent size of the icon under the pointer.
    dock_size: f32 = 140.0f32,
    alt_tab: bool = false,
    alt_tab_style: AltTabStyle = AltTabStyle::Ring,
    show_all_tray_icons: bool = false,
    hide_windows_taskbar: bool = true,
    autohide_when_side: bool = false,
    pinned: Vec<String> = Vec::<String>::new(),
});

section!(Panels {
    mirror_notifications: bool = true,
    notification_seconds: u32 = 5u32,
    notifications_tab: bool = true,
    clock_times: bool = false,
    files_tab: bool = true,
    captures_to_shelf: bool = true,
    send_to_phone: bool = true,
    copied_text_on_phone: bool = true,
    clipboard_history: bool = true,
    clipboard_layout: ClipboardLayout = ClipboardLayout::Cards,
    clipboard_keep: u32 = 12u32,
    clipboard_hours: u32 = 24u32,
    /// Do not record copies from password managers (clipboard "exclude from history" formats).
    clipboard_skip_sensitive: bool = true,
    controls_tab: bool = true,
    web_tab: bool = true,
    web_sites: Vec<String> = strs(&["https://music.youtube.com", "https://www.youtube.com", "https://open.spotify.com"]),
    web_extensions: Vec<String> = Vec::<String>::new(),
    deck_tab: bool = true,
    /// PC Deck is opt-in: its LAN server (HTTPS, QR pairing) runs only when this is on.
    deck_enabled: bool = false,
    /// Master switch for the LAN phone server (send to phone + PC Deck); off until the user opts in.
    phone_link: bool = false,
    /// LAN port for the phone features (PC Deck, send to phone).
    lan_port: u16 = 47901u16,
    /// Phones approved on this PC (device ids).
    deck_phones: Vec<String> = Vec::<String>::new(),
    widgets_tab: bool = true,
    launcher_tab: bool = true,
    record_mic: bool = true,
    record_pc_sound: bool = true,
    /// Six launcher slots: app/file/shortcut paths, "" = empty.
    launcher_slots: Vec<String> = strs(&["", "", "", "", "", ""]),
});

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopWidget {
    pub id: String,
    pub monitor: String,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoItem {
    pub text: String,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReminderItem {
    /// Unix seconds (UTC).
    pub at: i64,
    pub text: String,
}

section!(Widgets {
    day_clock_desktop: bool = false,
    day_clock_size: f32 = 100.0f32,
    day_clock_style: DayClockStyle = DayClockStyle::Classic,
    day_clock_colour: String = "#FFFFFF",
    /// Island widgets, in order.
    island: Vec<String> = strs(&["today", "focus", "weather", "system"]),
    desktop: Vec<DesktopWidget> = Vec::<DesktopWidget>::new(),
    lock_desktop: bool = false,
    calendar_ics: String = "",
    focus_minutes: u32 = 25u32,
    break_minutes: u32 = 5u32,
    /// Weather place; "" = city of the time zone.
    place: String = "",
    weather_look: WeatherLook = WeatherLook::Minimal,
    time_format: TimeFormat = TimeFormat::System,
    world_clock: String = "New York",
    second_city: String = "",
    third_city: String = "",
    photos_folder: String = "",
    countdown_title: String = "",
    /// YYYY-MM-DD.
    countdown_date: String = "",
    currencies: String = "USD: EUR, INR",
    sites: String = "",
    ping_host: String = "1.1.1.1",
    net_unit: NetUnit = NetUnit::Bytes,
    temp_unit: TempUnit = TempUnit::Celsius,
    reminder_sound: ReminderSound = ReminderSound::UntilAnswer,
    /// Symbols and alerts ("BTC>70000").
    ticker: Vec<String> = Vec::<String>::new(),
    desktop_layer: DesktopLayer = DesktopLayer::Normal,
    /// To-do widget items.
    todos: Vec<TodoItem> = Vec::<TodoItem>::new(),
    /// Note widget text.
    note: String = "",
    /// Pending reminders.
    reminders: Vec<ReminderItem> = Vec::<ReminderItem>::new(),
});

section!(Wallpaper {
    enabled: bool = false,
    video: String = "",
    hue: f32 = 0.0f32,
    saturation: f32 = 100.0f32,
    brightness: f32 = 0.0f32,
    contrast: f32 = 100.0f32,
});

section!(Calls {
    call_timer: bool = true,
    mic_hud: bool = true,
    call_tab: bool = true,
    meeting_clock: bool = true,
    /// Camera mirror button in the card's tab bar row.
    mirror: bool = true,
    /// Mirror "ring light": brightens the card border while the mirror is open.
    mirror_ring_light: bool = false,
    /// Camera device id for the mirror and the Calls tab; "" = default.
    camera: String = "",
});

section!(Streaming {
    obs: bool = false,
    obs_host: String = "127.0.0.1",
    obs_port: u16 = 4455u16,
    /// Input slot only: a typed password is moved into `obs_password_dpapi` (DPAPI, this Windows user) and
    /// this field is cleared again, so plain text never reaches settings.json.
    obs_password: String = "",
    obs_password_dpapi: String = "",
    /// Keep (re)connecting while OBS is not running; off = connect only when asked (hotkey, Connect button).
    obs_auto_connect: bool = true,
    /// Chat drawer overlay mode: click-through, no header (turn off to move it).
    chat_overlay: bool = false,
    twitch_channel: String = "",
    /// A channel handle (@name), channel id (UC...), channel/video URL or video id.
    youtube_channel: String = "",
    /// Chat drawer look: background "#RRGGBB" + opacity (percent), text colour, text size (DIP).
    chat_background: String = "#000000",
    chat_opacity: f32 = 75.0f32,
    chat_text_colour: String = "#FFFFFF",
    chat_text_size: f32 = 13.0f32,
    /// New messages pop in and disappear after a while instead of staying.
    chat_popups: bool = false,
    /// Drawer top-left (screen px); None = right edge of the main monitor.
    chat_pos: Option<[i32; 2]> = None::<[i32; 2]>,
});

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRule {
    /// Executable name, e.g. "game.exe".
    pub exe: String,
    /// "hide" (island hidden while it is in front) | "strip" (treat as a game) | "normal" (never a game).
    pub action: String,
}

section!(Gaming {
    hide_in_fullscreen: bool = false,
    gamer_overlay: bool = true,
    overlay_everywhere: bool = false,
    overlay_every_fullscreen: bool = false,
    fps: bool = true,
    cpu: bool = true,
    gpu: bool = true,
    ram: bool = true,
    network: bool = true,
    upload: bool = true,
    clock: bool = true,
    usage_bars: bool = false,
    strip_background: StripBackground = StripBackground::Black,
    rules: Vec<AppRule> = Vec::<AppRule>::new(),
    /// The FPS counter asked once for its permission (Performance Log Users).
    fps_permission_asked: bool = false,
});

section!(Agents {
    show: bool = true,
    /// Agents tab in the card.
    tab: bool = true,
    notify_needs_you: bool = true,
    needs_you_sound: bool = true,
    notify_done: bool = true,
    /// Names of custom agents allowed to report through the HTTP endpoint.
    custom: Vec<String> = Vec::<String>::new(),
    /// Plan usage limits (Codex session logs, Claude Code status line) in the Agents tab.
    limits: bool = true,
    /// The resting pill shows the most used limit (below music and other activities).
    limits_on_pill: bool = false,
});

section!(Tools {
    /// Folders separated by ';'.
    export_folders: String = "",
    night_light_warning: bool = true,
    media_info_on_drop: bool = true,
    notify_endpoint: bool = true,
    port: u16 = 47900u16,
});

section!(/// Global hotkeys as "Ctrl+Alt+N"; "" = not set.
    Keys {
    toggle_card: String = "Ctrl+Alt+N",
    play_pause: String = "Ctrl+Alt+P",
    timer: String = "Ctrl+Alt+T",
    hide: String = "Ctrl+Alt+H",
    mic_mute: String = "Ctrl+Alt+M",
    obs_record: String = "Ctrl+Alt+R",
    obs_stream: String = "",
    next_audio_output: String = "Ctrl+Alt+O",
    power_mode: String = "",
    colour_pick: String = "Ctrl+Alt+C",
    screenshot: String = "Ctrl+Alt+S",
    screen_record: String = "Ctrl+Alt+Shift+R",
    new_reminder: String = "",
    stream_chat: String = "Ctrl+Alt+Shift+C",
    mirror: String = "",
    launcher: Vec<String> = strs(&["", "", "", "", "", ""]),
    /// The first-run welcome and tour were shown (tray "Getting started" / "Take the tour" repeat them).
    welcome_shown: bool = false,
});

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub general: General,
    pub accessibility: Accessibility,
    pub appearance: Appearance,
    pub island: Island,
    pub huds: Huds,
    pub taskbar: Taskbar,
    pub panels: Panels,
    pub widgets: Widgets,
    pub wallpaper: Wallpaper,
    pub calls: Calls,
    pub streaming: Streaming,
    pub gaming: Gaming,
    pub agents: Agents,
    pub tools: Tools,
    pub keys: Keys,
    /// Session-only state, never written to settings.json.
    #[serde(skip)]
    pub runtime: Runtime,
}

/// Runtime flags for this session only (`--safe`). Safe-mode overrides live here, never in the file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Runtime {
    pub safe_mode: bool,
}

/// True when the changed `paths` (from `Event::SettingsChanged`) cover `key`: the key itself, a parent
/// (`"island"` or `""` covers `"island.position"`) or a child (`"island.position"` touches `"island"`).
pub fn touched(paths: &[String], key: &str) -> bool {
    fn under(parent: &str, child: &str) -> bool {
        parent.is_empty() || (child.len() > parent.len() && child.starts_with(parent) && child.as_bytes()[parent.len()] == b'.')
    }
    paths.iter().any(|p| p == key || under(p, key) || under(key, p))
}

impl Settings {
    /// Sets one value by dotted path (`"appearance.surface"`). The whole result must still deserialize,
    /// so a wrong type or an unknown choice is rejected and `self` stays unchanged.
    pub fn set_path(&mut self, path: &str, value: Value) -> Result<(), String> {
        let mut root = serde_json::to_value(&*self).map_err(|e| e.to_string())?;
        let slot = path
            .split('.')
            .try_fold(&mut root, |v, k| match v {
                Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
                _ => v.get_mut(k),
            })
            .ok_or_else(|| format!("unknown setting {path}"))?;
        *slot = value;
        let mut s: Settings = serde_json::from_value(root).map_err(|e| format!("{path}: {e}"))?;
        s.runtime = std::mem::take(&mut self.runtime);
        *self = s;
        Ok(())
    }

    pub fn get_path(&self, path: &str) -> Option<Value> {
        let root = serde_json::to_value(self).ok()?;
        path.split('.').try_fold(root, |v, k| v.get(k).cloned())
    }

    /// Loads leniently: a value that no longer fits the schema falls back to its default
    /// instead of throwing away the whole file.
    fn from_value_lenient(v: &Value) -> Settings {
        fn walk(v: &Value, path: &str, out: &mut Vec<(String, Value)>) {
            match v {
                Value::Object(m) => {
                    for (k, c) in m {
                        let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                        walk(c, &p, out);
                    }
                }
                _ if !path.is_empty() => out.push((path.to_string(), v.clone())),
                _ => {}
            }
        }
        let mut leaves = Vec::new();
        walk(v, "", &mut leaves);
        let mut s = Settings::default();
        for (p, v) in leaves {
            if let Err(e) = s.set_path(&p, v) {
                crate::log_warn!("settings: dropped {e}");
            }
        }
        s
    }
}

pub fn path() -> PathBuf {
    crate::log::data_dir().join("settings.json")
}

pub fn load() -> Settings {
    let p = path();
    for file in [p.clone(), p.with_extension("json.bak")] {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        // Through `Value` only: `set_path` already needs `Settings: Deserialize` from a `Value`, and a second
        // instantiation straight from text would add ~200 KB of code to the exe.
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            crate::log_warn!("settings: {} is not JSON", file.display());
            continue;
        };
        match serde_json::from_value::<Settings>(v.clone()) {
            Ok(s) => return s,
            Err(e) => {
                crate::log_warn!("settings: {} did not parse ({e}), loading leniently", file.display());
                return Settings::from_value_lenient(&v);
            }
        }
    }
    Settings::default()
}

/// Atomic save: write `settings.json.tmp`, keep the current file as `.bak`, rename tmp over it.
pub fn save(s: &Settings) -> std::io::Result<()> {
    use std::io::Write;
    let p = path();
    let tmp = p.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(&serde_json::to_value(s)?)?)?; // one Settings serializer (to_value) in the exe
        f.sync_all()?;
    }
    if p.exists() {
        std::fs::copy(&p, p.with_extension("json.bak"))?;
    }
    std::fs::rename(&tmp, &p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn set_path_validates() {
        let mut s = Settings::default();
        s.set_path("appearance.surface", json!("liquid_glass")).unwrap();
        assert_eq!(s.appearance.surface, Surface::LiquidGlass);
        assert!(s.set_path("appearance.surface", json!("nope")).is_err());
        assert!(s.set_path("island.open_delay_ms", json!("fast")).is_err());
        assert!(s.set_path("no.such", json!(1)).is_err());
        s.set_path("keys.launcher.2", json!("Ctrl+1")).unwrap();
        assert_eq!(s.keys.launcher[2], "Ctrl+1");
        assert_eq!(s.appearance.surface, Surface::LiquidGlass);
    }

    #[test]
    fn lenient_load_keeps_good_values() {
        let v = json!({"island": {"open_delay_ms": 300, "position": "bogus"}, "appearance": {"surface": "graphite"}});
        let s = Settings::from_value_lenient(&v);
        assert_eq!(s.island.open_delay_ms, 300);
        assert_eq!(s.island.position, Position::Center);
        assert_eq!(s.appearance.surface, Surface::Graphite);
    }

    #[test]
    fn touched_covers_sections() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(touched(&p(&["island"]), "island.position"));
        assert!(touched(&p(&["island.position"]), "island"));
        assert!(touched(&p(&["island.position"]), "island.position"));
        assert!(touched(&p(&[""]), "appearance.surface"));
        assert!(!touched(&p(&["island.positions"]), "island.position"));
        assert!(!touched(&p(&["islander"]), "island"));
        assert!(!touched(&p(&["appearance.surface"]), "island"));
    }

    #[test]
    fn runtime_survives_set_and_is_not_saved() {
        let mut s = Settings::default();
        s.runtime.safe_mode = true;
        s.set_path("island.open_delay_ms", json!(200)).unwrap();
        assert!(s.set_path("island.open_delay_ms", json!("x")).is_err());
        assert!(s.runtime.safe_mode);
        assert!(!serde_json::to_string(&s).unwrap().contains("safe_mode"));
    }

    #[test]
    fn defaults_roundtrip() {
        let s = Settings::default();
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, back);
        let partial: Settings = serde_json::from_str(r#"{"island":{"open_delay_ms":90}}"#).unwrap();
        assert_eq!(partial.island.open_delay_ms, 90);
        assert!(partial.huds.volume);
    }
}
