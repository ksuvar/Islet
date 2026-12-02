//! Updates. With "Check for updates automatically" on (default), Islet asks GitHub for the latest release
//! at most once a day, a few minutes after start, never while a fullscreen game is in front and never in
//! safe mode; each check is one short-lived thread (WinHTTP, `widgets::http_get`). "Check now" works even
//! with automatic checks off.
//!
//! A newer version shows a notice that opens the Update tab (`island/tabs/update.rs`) and a row in
//! Settings > General: Update / Later / Skip this version. Nothing is installed until the user clicks
//! Update: then the release's IsletSetup asset is downloaded to %TEMP%, its SHA-256 is checked against the
//! `.sha256` asset next to it. When this copy is the registered install it runs with `/S /D=<this folder>`;
//! the setup closes Islet, upgrades it in place and starts it again. A copy that is not installed (a
//! portable zip) opens the setup window instead, so the user picks where it goes. Only assets of this
//! repository's releases are accepted; the checksum proves the download is intact, not who made it.
//!
//! IPC actions: `update.check_now`, `update.install`, `update.later`, `update.skip`. Progress is reported on
//! the settings status key `update` and as `Event::Custom(STATE, {"text", "tone"})` for the tab.
//! Also here: the AppUserModelID shared with the installer's shortcuts, and the "WebView2 is missing"
//! explanation the settings window shows when the runtime is not installed.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice, Sender};
use crate::i18n::t;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

pub const LATEST_URL: &str = "https://api.github.com/repos/ksuvar/Islet/releases/latest";
/// The installer's shortcuts carry the same id (setup/src/install.rs `AUMID`).
pub const APP_ID: &str = "Islet.App";
const TIMER: &str = "update.check";
/// Tab state text: `{"text": .., "tone": ""|"ok"|"error"}`.
pub const STATE: &str = "update.state";
const RESULT: &str = "update.result";
const DAY: u64 = 24 * 60 * 60;
const FIRST_DELAY_S: u64 = 4 * 60;
const GAME_RETRY_S: u64 = 15 * 60;
/// The setup's Settings > Apps entry (setup/src/logic.rs `UNINSTALL_KEY`).
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Islet";
/// Release assets must come from here (`browser_download_url`).
const ASSET_PREFIX: &str = "https://github.com/ksuvar/Islet/releases/download/";

// ---- pure logic (unit tested) ----------------------------------------------------------------------

/// `1.2.3`, `v1.2`, `1.2.3-beta.1` -> (major, minor, patch, pre-release).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
        Some(_) => return None,
        None => (s, None),
    };
    let core = core.split('+').next()?;
    let mut n = core.split('.').map(|p| if p.is_empty() || p.len() > 9 { None } else { p.parse::<u64>().ok() });
    let major = n.next()??;
    let minor = n.next().unwrap_or(Some(0))?;
    let patch = n.next().unwrap_or(Some(0))?;
    if n.next().is_some() {
        return None;
    }
    Some((major, minor, patch, pre))
}

/// True when `candidate` is a newer version than `current`. A pre-release sorts before its release.
/// shortcut: pre-release tags compare as plain strings (beta.10 < beta.9); fine while releases are plain.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (Some(a), Some(b)) = (parse_version(candidate), parse_version(current)) else { return false };
    match (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)) {
        std::cmp::Ordering::Equal => match (&a.3, &b.3) {
            (None, Some(_)) => true,
            (Some(x), Some(y)) => x > y,
            _ => false,
        },
        o => o.is_gt(),
    }
}

#[derive(Debug, PartialEq, Clone)]
pub struct Release {
    pub version: String,
    pub setup_name: String,
    pub setup_url: String,
    pub sha_url: String,
}

/// The parts of GitHub's "latest release" JSON we use. Only this repository's release assets are accepted.
pub fn parse_release(body: &str) -> Option<Release> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(Deserialize)]
    struct Rel {
        tag_name: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    let r: Rel = serde_json::from_str(body).ok()?;
    if r.draft || r.prerelease || parse_version(&r.tag_name).is_none() {
        return None;
    }
    let ours = |a: &&Asset| a.browser_download_url.starts_with(ASSET_PREFIX);
    let setup = r.assets.iter().filter(ours).find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.starts_with("isletsetup") && n.ends_with(".exe")
    })?;
    let sha = r.assets.iter().filter(ours).find(|a| a.name.eq_ignore_ascii_case(&format!("{}.sha256", setup.name)))?;
    Some(Release {
        version: r.tag_name.trim_start_matches(['v', 'V']).to_string(),
        setup_name: setup.name.clone(),
        setup_url: setup.browser_download_url.clone(),
        sha_url: sha.browser_download_url.clone(),
    })
}

/// `bytes` match the first token of a `.sha256` file (`<64 hex>  <file name>`, any case).
pub fn sha256_matches(bytes: &[u8], sha_file: &str) -> bool {
    use sha2::{Digest, Sha256};
    let Some(want) = sha_file.split_whitespace().next() else { return false };
    if want.len() != 64 || !want.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let got: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    got.eq_ignore_ascii_case(want)
}

/// Seconds until the next automatic check: at least `FIRST_DELAY_S` after start, once a day.
pub fn next_check_in(now: u64, last: u64) -> u64 {
    (last.saturating_add(DAY)).saturating_sub(now).clamp(FIRST_DELAY_S, DAY)
}

/// A file name we write into %TEMP%: only the asset's own simple name.
fn safe_name(name: &str) -> Option<&str> {
    (!name.is_empty() && name.len() < 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) && !name.starts_with('.')).then_some(name)
}

// ---- network (short-lived threads) -----------------------------------------------------------------

fn fetch_latest() -> Result<Release, String> {
    let body = crate::widgets::http_get::get(LATEST_URL, 1 << 20).map_err(|e| e.message())?;
    parse_release(&String::from_utf8_lossy(&body)).ok_or_else(|| "no installer in the latest release".to_string())
}

/// `InstallLocation` of the installed Islet, if any.
fn installed_dir() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY), w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) }.ok().ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)])))
}

/// Same folder, ignoring case and a trailing backslash.
pub fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    let n = |p: &std::path::Path| p.display().to_string().trim_end_matches(['\\', '/']).to_lowercase();
    n(a) == n(b)
}

/// Downloads and checks the setup, then runs it and waits for it. Returns (version, silent, exit code);
/// a silent setup closes Islet, so getting here at all means it stopped early.
fn download_and_run(tx: &Sender) -> Result<(String, bool, i32), String> {
    let rel = fetch_latest()?;
    if !is_newer(&rel.version, env!("CARGO_PKG_VERSION")) {
        return Err(t("upd.latest").into());
    }
    let name = safe_name(&rel.setup_name).ok_or("bad asset name")?;
    let sha = crate::widgets::http_get::get(&rel.sha_url, 4096).map_err(|e| e.message())?;
    let exe = crate::widgets::http_get::get(&rel.setup_url, 128 << 20).map_err(|e| e.message())?;
    if !sha256_matches(&exe, &String::from_utf8_lossy(&sha)) {
        return Err(t("upd.verify_failed").into());
    }
    let dir = std::env::temp_dir().join("Islet-update");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(name);
    std::fs::write(&path, &exe).map_err(|e| e.to_string())?;
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).ok_or("no exe folder")?;
    // Only the registered install is upgraded silently; any other copy gets the setup window.
    let silent = installed_dir().is_some_and(|d| same_dir(&d, &here));
    crate::log_info!("update: running the {} installer (silent: {silent})", rel.version);
    let mut cmd = std::process::Command::new(&path);
    if silent {
        cmd.arg("/S").arg(format!("/D={}", here.display()));
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    report(tx, t(if silent { "upd.starting" } else { "upd.setup_open" }), "ok");
    let code = child.wait().map_err(|e| e.to_string())?.code().unwrap_or(-1);
    Ok((rel.version, silent, code))
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        crate::log_warn!("update: cannot start a thread: {e}");
    }
}

fn report(tx: &Sender, text: &str, tone: &str) {
    tx.send(Event::Custom("settings_ui.status", json!({"key": "update", "text": text, "tone": tone})));
    tx.send(Event::Custom(STATE, json!({"text": text, "tone": tone})));
}

// ---- feature ---------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Updater {
    game: bool,
    busy: bool,
}

impl Updater {
    fn schedule(&self, ctx: &mut Ctx) {
        let secs = next_check_in(crate::crash::now(), ctx.settings().general.update_checked);
        self.schedule_in(ctx, secs);
    }

    fn schedule_in(&self, ctx: &mut Ctx, secs: u64) {
        ctx.timers.kill(TIMER);
        let s = ctx.settings();
        if s.runtime.safe_mode || !s.general.check_updates {
            return;
        }
        ctx.timers.set(TIMER, (secs * 1000) as u32, false);
    }

    fn check(&mut self, ctx: &mut Ctx, manual: bool) {
        if self.busy {
            return;
        }
        self.busy = true;
        if manual {
            crate::settings_ui::status("update", t("upd.checking"), "");
        }
        let tx = ctx.sender.clone();
        spawn("islet-update", move || {
            let r = fetch_latest();
            tx.send(Event::Custom(RESULT, match r {
                Ok(rel) => json!({"manual": manual, "version": rel.version}),
                Err(e) => json!({"manual": manual, "error": e}),
            }));
        });
    }

    fn result(&mut self, ctx: &mut Ctx, v: &serde_json::Value) {
        self.busy = false;
        let manual = v["manual"].as_bool().unwrap_or(false);
        if let Some(e) = v["error"].as_str() {
            crate::log_warn!("update: check failed: {e}");
            if manual {
                crate::settings_ui::status("update", &t("upd.failed").replace("{e}", e), "error");
            }
            // Offline at boot is common: the last check stays as it was and the next try comes soon.
            self.schedule_in(ctx, GAME_RETRY_S);
            return;
        }
        let now = crate::crash::now();
        ctx.update_settings("general.update_checked", |s| s.general.update_checked = now);
        self.schedule(ctx);
        let ver = v["version"].as_str().unwrap_or_default().to_string();
        let newer = is_newer(&ver, env!("CARGO_PKG_VERSION"));
        let skipped = !manual && ctx.settings().general.skip_version == ver;
        if !newer || skipped {
            if manual {
                crate::settings_ui::status("update", t("upd.latest"), "ok");
            }
            return;
        }
        crate::log_info!("update: {ver} is available");
        let text = t("upd.available").replace("{v}", &ver);
        crate::settings_ui::status("update", &text, "ok");
        let fresh = ctx.settings().general.update_available != ver;
        ctx.update_settings("general.update_available", |s| s.general.update_available = ver.clone());
        if fresh || manual {
            ctx.island.push_notice(Notice { id: "update".into(), icon: '\u{E896}', title: text, body: t("upd.notice_body").into(), ms: 8000, tab: Some("update") });
        }
    }

    fn install(&mut self, ctx: &mut Ctx) {
        if self.busy {
            return;
        }
        self.busy = true;
        let tx = ctx.sender.clone();
        report(&tx, t("upd.downloading"), "");
        spawn("islet-update", move || {
            match download_and_run(&tx) {
                // A silent setup that returns did not restart Islet; the setup window returns 0 when closed.
                Ok((_, silent, code)) if silent || code != 0 => {
                    crate::log_warn!("update: the setup stopped with exit code {code}");
                    report(&tx, &t("upd.setup_failed").replace("{c}", &code.to_string()), "error");
                }
                Ok((v, ..)) => report(&tx, &t("upd.available").replace("{v}", &v), "ok"),
                Err(e) => {
                    crate::log_warn!("update: {e}");
                    report(&tx, &t("upd.install_failed").replace("{e}", &e), "error");
                }
            }
            tx.send(Event::Custom(RESULT, json!({"install_done": true})));
        });
    }
}

impl Feature for Updater {
    fn id(&self) -> &'static str {
        "update"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        // After an upgrade (or a downgrade) the remembered release may be this one or older.
        let a = ctx.settings().general.update_available.clone();
        if !a.is_empty() && !is_newer(&a, env!("CARGO_PKG_VERSION")) {
            ctx.update_settings("general.update_available", |s| s.general.update_available.clear());
        }
        // The setup an earlier update downloaded (best effort; it may still be exiting).
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("Islet-update"));
        self.schedule(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Timer(TIMER) if self.game => ctx.timers.set(TIMER, (GAME_RETRY_S * 1000) as u32, false),
            Event::Timer(TIMER) => self.check(ctx, false),
            Event::GameFullscreen(on, _) => self.game = *on,
            Event::SettingsChanged(p) if crate::settings::touched(p, "general.check_updates") => self.schedule(ctx),
            Event::Custom(RESULT, v) if v["install_done"].as_bool() == Some(true) => self.busy = false,
            Event::Custom(RESULT, v) => self.result(ctx, v),
            Event::Action(Action::Ipc(name, _)) => match name.as_str() {
                "update.check_now" => self.check(ctx, true),
                "update.install" => self.install(ctx),
                "update.later" => ctx.update_settings("general.update_available", |s| s.general.update_available.clear()),
                "update.skip" => ctx.update_settings("general", |s| s.general.skip_version = std::mem::take(&mut s.general.update_available)),
                _ => {}
            },
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(TIMER);
    }
}

/// Taskbar pins and the installer's shortcuts group with the running Islet (call once, early in main).
pub fn set_app_id() {
    let _ = unsafe { windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&windows::core::HSTRING::from(APP_ID)) };
}

/// The settings window could not start WebView2: say what is missing and offer Microsoft's download page.
/// Runs the dialog on its own thread so the island keeps working; one dialog at a time.
pub fn webview2_missing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static OPEN: AtomicBool = AtomicBool::new(false);
    if OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    spawn("islet-webview2", || {
        if crate::crash::ask(None, t("webview.missing"), t("webview.missing_body"), &[(100, t("webview.get"))]) == 100 {
            crate::shell::open_path(std::path::Path::new("https://developer.microsoft.com/microsoft-edge/webview2/"));
        }
        OPEN.store(false, Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3, None)));
        assert_eq!(parse_version("0.2"), Some((0, 2, 0, None)));
        assert_eq!(parse_version("1.0.0-beta.2"), Some((1, 0, 0, Some("beta.2".into()))));
        assert_eq!(parse_version("1.0.0+build"), Some((1, 0, 0, None)));
        assert_eq!(parse_version("x1"), None);
        assert_eq!(parse_version("1..2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("1.0-"), None);
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("1.0.0", "1.0.0-rc.1"));
        assert!(is_newer("1.0.0-rc.2", "1.0.0-rc.1"));
        assert!(!is_newer("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
    }

    #[test]
    fn release_json() {
        let body = r#"{"tag_name":"v0.3.1","draft":false,"prerelease":false,"name":"Islet 0.3.1","assets":[
            {"name":"Islet-0.3.1-portable.zip","browser_download_url":"https://github.com/ksuvar/Islet/releases/download/v0.3.1/Islet-0.3.1-portable.zip"},
            {"name":"IsletSetup-0.3.1.exe.sha256","browser_download_url":"https://github.com/ksuvar/Islet/releases/download/v0.3.1/IsletSetup-0.3.1.exe.sha256"},
            {"name":"IsletSetup-0.3.1.exe","browser_download_url":"https://github.com/ksuvar/Islet/releases/download/v0.3.1/IsletSetup-0.3.1.exe"}]}"#;
        let r = parse_release(body).unwrap();
        assert_eq!(r.version, "0.3.1");
        assert_eq!(r.setup_name, "IsletSetup-0.3.1.exe");
        assert!(r.setup_url.ends_with("/IsletSetup-0.3.1.exe"));
        assert!(r.sha_url.ends_with(".exe.sha256"));
        // No checksum asset, a foreign host, a draft or a bad tag: nothing to install.
        assert!(parse_release(&body.replace("IsletSetup-0.3.1.exe.sha256", "other.sha256")).is_none());
        assert!(parse_release(&body.replace("https://github.com/ksuvar/Islet/releases/download/v0.3.1/IsletSetup-0.3.1.exe\"", "https://evil.example/IsletSetup.exe\"")).is_none());
        assert!(parse_release(&body.replace("\"draft\":false", "\"draft\":true")).is_none());
        // Another repository's release assets are not ours.
        assert!(parse_release(&body.replace("github.com/ksuvar/Islet/", "github.com/someone/Islet/")).is_none());
        assert!(parse_release(&body.replace("v0.3.1\",\"draft", "latest\",\"draft")).is_none());
        assert!(parse_release("not json").is_none());
    }

    #[test]
    fn sha256_check() {
        // SHA-256 of "abc".
        let h = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(sha256_matches(b"abc", &format!("{h}  IsletSetup-1.0.0.exe\n")));
        assert!(sha256_matches(b"abc", &h.to_uppercase()));
        assert!(!sha256_matches(b"abd", h));
        assert!(!sha256_matches(b"abc", ""));
        assert!(!sha256_matches(b"abc", &h[..63]));
        assert!(!sha256_matches(b"abc", "<html>not found</html>"));
    }

    #[test]
    fn schedule_and_names() {
        assert_eq!(next_check_in(1_000_000, 0), FIRST_DELAY_S);
        assert_eq!(next_check_in(1_000_000, 1_000_000), DAY);
        assert_eq!(next_check_in(1_000_000, 1_000_000 - DAY + 3600), 3600);
        assert_eq!(next_check_in(1_000_000, 1_000_000 - DAY + 10), FIRST_DELAY_S);
        assert_eq!(safe_name("IsletSetup-1.0.0.exe"), Some("IsletSetup-1.0.0.exe"));
        assert_eq!(safe_name("..\\x.exe"), None);
        assert_eq!(safe_name(".exe"), None);
        assert!(same_dir(std::path::Path::new("C:\\Apps\\Islet\\"), std::path::Path::new("c:\\apps\\islet")));
        assert!(!same_dir(std::path::Path::new("C:\\Apps\\Islet2"), std::path::Path::new("C:\\Apps\\Islet")));
    }
}
