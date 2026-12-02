//! Live wallpaper: a video behind the desktop icons on every monitor (Settings, Wallpaper).
//!
//! UI thread (this file): settings, the file picker, what hides the desktop (WinEvents on foreground,
//! minimize and the foreground process's moves; session lock; battery saver; display changes) and the
//! video windows inside Explorer's desktop layer (`desktop.rs`). The decoding and drawing run on the
//! `player.rs` thread, which exists only while the wallpaper is attached.
//!
//! Plays only while some monitor shows the desktop; pauses under maximized / fullscreen windows, on lock
//! and in battery saver; after a minute unseen everything is released and the normal wallpaper is back.
//! Off in safe mode. The normal wallpaper is restored on exit, and after a crash by the watchdog
//! (`restore_if_left`).

pub(crate) mod desktop;
mod player;
pub(crate) mod policy;

pub use desktop::restore_if_left;

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::i18n::t;
use crate::settings::touched;
use policy::Facts;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Power::*;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::SystemServices::GUID_POWER_SAVING_STATUS;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{Common::COMDLG_FILTERSPEC, *};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Named timer: release the player after a minute without anything to show.
const RELEASE: &str = "wallpaper.release";

#[derive(Default)]
pub struct Wallpaper {
    /// Hooks and notifications are registered (the feature is on).
    armed: bool,
    hooks: Vec<HWINEVENTHOOK>,
    /// Location-change hook of the foreground process.
    follow: Option<(u32, HWINEVENTHOOK)>,
    power: Option<HPOWERNOTIFY>,
    msg: Option<HWND>,
    locked: bool,
    saver: bool,
    /// The video that failed to play (not retried until the setting changes).
    failed: Option<String>,
    /// Video windows: (hwnd, monitor rect).
    windows: Vec<(HWND, policy::Px)>,
    player: Option<player::Player>,
}

impl Feature for Wallpaper {
    fn id(&self) -> &'static str {
        "wallpaper"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        desktop::init(ctx.sender.clone());
        restore_if_left();
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if touched(p, "wallpaper") => {
                if touched(p, "wallpaper.video") {
                    self.failed = None;
                }
                self.sync(ctx);
            }
            Event::Action(Action::Ipc(name, _)) if name == "wallpaper.pick" => {
                let tx = ctx.sender.clone();
                crate::settings_ui::dialog_thread(pick, move |p| {
                    if let Some(p) = p {
                        tx.send(Event::Custom("wallpaper.picked", p.into()));
                    }
                });
            }
            Event::Custom("wallpaper.picked", path) => {
                let _ = ctx.set_setting("wallpaper.video", path.clone());
                let _ = ctx.set_setting("wallpaper.enabled", serde_json::json!(true));
            }
            Event::Custom("wallpaper.shell", _) => {
                desktop::PENDING.set(false);
                self.update(ctx);
            }
            Event::Custom("wallpaper.display", _) | Event::ShellRestarted { .. } if self.armed => {
                // New monitor layout or a new Explorer: rebuild the windows.
                self.release();
                self.update(ctx);
            }
            Event::Custom("wallpaper.error", _) if self.player.is_some() => {
                self.failed = Some(ctx.settings().wallpaper.video.clone());
                // No hooks or wakeups until another video is chosen.
                self.disarm();
                ctx.timers.kill(RELEASE);
                ctx.island.push_notice(Notice {
                    id: "wallpaper.error".into(),
                    icon: '\u{E714}',
                    title: t("wallpaper.notice.failed_title").into(),
                    body: t("wallpaper.notice.failed_body").into(),
                    ms: 5000,
                    tab: None,
                });
            }
            Event::Timer(RELEASE) => {
                self.release();
                crate::app::schedule_trim(ctx, 1000);
            }
            Event::WinMsg { msg, wparam, data, .. } if self.armed => {
                match *msg {
                    WM_WTSSESSION_CHANGE if *wparam == WTS_SESSION_LOCK as usize => self.locked = true,
                    WM_WTSSESSION_CHANGE if *wparam == WTS_SESSION_UNLOCK as usize => self.locked = false,
                    WM_POWERBROADCAST if *wparam == PBT_POWERSETTINGCHANGE as usize && data.len() >= 24 && data[..16] == GUID_POWER_SAVING_STATUS.to_u128().to_le_bytes()[..] => {
                        self.saver = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) != 0;
                    }
                    _ => return,
                }
                self.update(ctx);
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        self.disarm();
    }
}

impl Wallpaper {
    /// Enabled, not safe mode, and a readable video that has not failed.
    fn on(&self, ctx: &Ctx) -> bool {
        let s = ctx.settings();
        let v = &s.wallpaper.video;
        s.wallpaper.enabled && !s.runtime.safe_mode && policy::is_video(v) && std::path::Path::new(v.trim()).is_file() && self.failed.as_deref() != Some(v)
    }

    /// Arms or disarms by settings, then re-decides.
    fn sync(&mut self, ctx: &mut Ctx) {
        if self.on(ctx) {
            self.arm(ctx);
            self.update(ctx);
        } else {
            self.disarm();
            ctx.timers.kill(RELEASE);
        }
    }

    fn arm(&mut self, ctx: &mut Ctx) {
        if self.armed {
            return;
        }
        self.armed = true;
        unsafe {
            let hook = |a, b| SetWinEventHook(a, b, None, Some(desktop::on_winevent), 0, 0, WINEVENT_OUTOFCONTEXT);
            self.hooks = [hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND), hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND)]
                .into_iter()
                .filter(|h| !h.is_invalid())
                .collect();
            let _ = WTSRegisterSessionNotification(ctx.hwnd, NOTIFY_FOR_THIS_SESSION);
            self.power = RegisterPowerSettingNotification(HANDLE(ctx.hwnd.0), &GUID_POWER_SAVING_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE).ok();
            let mut ps = SYSTEM_POWER_STATUS::default();
            self.saver = GetSystemPowerStatus(&mut ps).is_ok() && ps.SystemStatusFlag == 1;
        }
        self.msg = desktop::message_window();
        self.locked = false;
    }

    fn disarm(&mut self) {
        self.release();
        if !std::mem::take(&mut self.armed) {
            return;
        }
        unsafe {
            for h in self.hooks.drain(..).chain(self.follow.take().map(|f| f.1)) {
                let _ = UnhookWinEvent(h);
            }
            // The session registration stays: other features may rely on it, and it costs nothing idle.
            if let Some(p) = self.power.take() {
                let _ = UnregisterPowerSettingNotification(p);
            }
        }
        if let Some(h) = self.msg.take() {
            desktop::destroy(h);
        }
    }

    /// Recomputes what is seen and tells the player (starting or scheduling its release as needed).
    fn update(&mut self, ctx: &mut Ctx) {
        if !self.armed {
            return;
        }
        self.follow_foreground();
        let mons = desktop::monitors();
        let covered = policy::covered(&desktop::windows(), &mons);
        let facts = Facts { on: self.on(ctx), locked: self.locked, battery_saver: self.saver, desktop_visible: covered.iter().any(|c| !c) };
        let s = &ctx.settings().wallpaper;
        let (video, matrix) = (s.video.trim().to_string(), policy::color_matrix(s));
        if !policy::should_play(facts) {
            if let Some(p) = &self.player {
                p.set(|w| w.play = false);
                if !ctx.timers.is_set(RELEASE) {
                    ctx.timers.set(RELEASE, policy::RELEASE_AFTER_MS, false);
                }
            }
            return;
        }
        ctx.timers.kill(RELEASE);
        if self.windows.iter().map(|w| w.1).ne(mons.iter().copied()) {
            self.release();
            let Some(host) = desktop::find_host() else {
                crate::log_warn!("wallpaper: no desktop layer found");
                return;
            };
            self.windows = mons.iter().filter_map(|&r| desktop::video_window(&host, r).map(|h| (h, r))).collect();
            crate::log_info!("wallpaper: attached {} window(s)", self.windows.len());
        }
        let targets: Vec<player::Target> = self.windows.iter().map(|&(h, r)| player::Target { hwnd: h.0 as isize, w: (r.2 - r.0) as u32, h: (r.3 - r.1) as u32 }).collect();
        let visible: Vec<bool> = self.windows.iter().map(|w| mons.iter().position(|m| *m == w.1).is_some_and(|i| !covered[i])).collect();
        let apply = |w: &mut player::Want| {
            w.targets = targets;
            w.visible = visible;
            w.video = video;
            w.matrix = matrix;
            w.play = true;
        };
        match &self.player {
            Some(p) => p.set(apply),
            None => {
                let mut w = player::Want::default();
                apply(&mut w);
                self.player = player::Player::start(w, ctx.sender.clone());
            }
        }
    }

    /// Location changes are hooked for the foreground process only (maximize, F11, drags).
    fn follow_foreground(&mut self) {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
            if self.follow.map(|f| f.0) == Some(pid) {
                return;
            }
            if let Some((_, h)) = self.follow.take() {
                let _ = UnhookWinEvent(h);
            }
            let h = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(desktop::on_winevent), pid, 0, WINEVENT_OUTOFCONTEXT);
            if pid != 0 && !h.is_invalid() {
                self.follow = Some((pid, h));
            }
        }
    }

    /// Ends the player, removes the video windows and gives the desktop its normal wallpaper back.
    fn release(&mut self) {
        let had = self.player.take().is_some() | !self.windows.is_empty();
        for (h, _) in self.windows.drain(..) {
            desktop::destroy(h);
        }
        if had {
            desktop::restore();
            crate::log_info!("wallpaper: released");
        }
    }
}

/// The video file picker (Settings, Wallpaper, Browse). Runs on `settings_ui::dialog_thread`.
fn pick(owner: Option<HWND>) -> Option<String> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let spec: String = policy::EXTENSIONS.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";");
        let (name, spec) = (HSTRING::from(t("wallpaper.filter")), HSTRING::from(spec));
        d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }]).ok()?;
        d.SetTitle(&HSTRING::from(t("wallpaper.dialog_title"))).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM).ok()?;
        d.Show(owner).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.filter(|s| policy::is_video(s))
    }
}
