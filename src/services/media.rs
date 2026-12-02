//! Now playing via GSMTC (GlobalSystemMediaTransportControlsSessionManager), fully event-driven:
//! session / media-properties / playback-info / timeline changes queue one coalesced `refresh` on the
//! service thread, which re-reads the current session and sends `Event::Media` when something actually
//! changed. Album art is decoded here with WIC (max 256 px, premultiplied BGRA) so the UI thread only
//! uploads it, together with the source app's icon (badge on the artwork).
//! Source filter (`island.music_from` / `island.music_apps`): when the current session's app is filtered
//! out, the first allowed session (a playing one first) is shown instead, or nothing.
//! Every call into the player (through the GSMTC broker) waits at most `CALL_TIMEOUT` ([`wait`]): a hung
//! player must not stall the shared service thread, which also runs the volume service.

use super::{ServiceCtx, call};
use crate::event::{Art, Event, MediaState, Sender};
use crate::settings::{MusicFrom, Settings};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream};
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;
use windows::core::*;
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

type Manager = GlobalSystemMediaTransportControlsSessionManager;
type Session = GlobalSystemMediaTransportControlsSession;

const ID: &str = "media";
const CALL_TIMEOUT: Duration = Duration::from_secs(3);

/// Like `join`, but gives up (and cancels) after `CALL_TIMEOUT`.
fn wait<T: RuntimeType + 'static>(op: IAsyncOperation<T>) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = tx.try_send(());
        Ok(())
    }))?;
    if rx.recv_timeout(CALL_TIMEOUT).is_err() {
        let _ = op.Cancel();
        return Err(Error::from(windows::Win32::Foundation::ERROR_TIMEOUT.to_hresult()));
    }
    op.GetResults()
}

#[derive(Debug, Clone, Copy)]
pub enum Cmd {
    PlayPause,
    Next,
    Prev,
    /// Seconds from the start of the track.
    Seek(f64),
}

pub fn control(c: Cmd) {
    call::<Media>(ID, move |m| {
        // The session the card shows, not the Windows current one (the source filter may differ).
        if let Some(s) = m.mgr.as_ref().and_then(|mgr| pick(mgr, &m.filter))
            && let Err(e) = exec(&s, c)
        {
            crate::log_warn!("media: {c:?} failed: {e}");
        }
    });
}

/// Queues one refresh; further events before it runs are folded into it (a track change fires several).
fn nudge(pending: &Arc<AtomicBool>) {
    if !pending.swap(true, Ordering::AcqRel) {
        call::<Media>(ID, |m| m.refresh());
    }
}

/// Event subscriptions on the current session; removed on drop.
struct Sub {
    app: String,
    session: Session,
    tokens: [i64; 3],
}

impl Drop for Sub {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}

fn subscribe(s: &Session, app: String, pending: &Arc<AtomicBool>) -> Result<Sub> {
    let (a, b, c) = (pending.clone(), pending.clone(), pending.clone());
    let tokens = [
        s.MediaPropertiesChanged(&TypedEventHandler::new(move |_: Ref<Session>, _: Ref<MediaPropertiesChangedEventArgs>| {
            nudge(&a);
            Ok(())
        }))?,
        s.PlaybackInfoChanged(&TypedEventHandler::new(move |_: Ref<Session>, _: Ref<PlaybackInfoChangedEventArgs>| {
            nudge(&b);
            Ok(())
        }))?,
        s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_: Ref<Session>, _: Ref<TimelinePropertiesChangedEventArgs>| {
            nudge(&c);
            Ok(())
        }))?,
    ];
    Ok(Sub { app, session: s.clone(), tokens })
}

/// True when `app` (an AUMID or exe name) may feed the island. Entries match case-insensitively as
/// substrings ("spotify" matches "Spotify.exe" and "SpotifyAB.SpotifyMusic_...!Spotify"). An empty list
/// filters nothing, so picking "only these apps" before adding any does not hide all music.
pub fn allowed(app: &str, mode: MusicFrom, apps: &[String]) -> bool {
    let app = app.to_lowercase();
    let hit = || apps.iter().map(|a| a.trim().to_lowercase()).any(|a| !a.is_empty() && app.contains(&a));
    match mode {
        _ if apps.iter().all(|a| a.trim().is_empty()) => true,
        MusicFrom::Every => true,
        MusicFrom::Only => hit(),
        MusicFrom::AllBut => !hit(),
    }
}

fn filter_of(s: &Settings) -> (MusicFrom, Vec<String>) {
    (s.island.music_from, s.island.music_apps.clone())
}

fn app_of(s: &Session) -> String {
    s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default()
}

/// The session to show: the current one if allowed, else an allowed playing one, else any allowed one.
fn pick(mgr: &Manager, (mode, apps): &(MusicFrom, Vec<String>)) -> Option<Session> {
    let cur = mgr.GetCurrentSession().ok();
    if cur.as_ref().is_none_or(|s| allowed(&app_of(s), *mode, apps)) {
        return cur;
    }
    let ok: Vec<Session> = mgr.GetSessions().ok()?.into_iter().filter(|s| allowed(&app_of(s), *mode, apps)).collect();
    let playing = |s: &&Session| {
        s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).ok() == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
    };
    ok.iter().find(playing).or(ok.first()).cloned()
}

#[derive(Default)]
pub struct Media {
    out: Option<Sender>,
    mgr: Option<Manager>,
    /// CurrentSessionChanged / SessionsChanged tokens.
    tokens: Option<(i64, i64)>,
    sub: Option<Sub>,
    last: Option<MediaState>,
    art: (String, Option<Arc<Art>>),
    /// Source app id and its icon.
    icon: (String, Option<Arc<Art>>),
    filter: (MusicFrom, Vec<String>),
    sent: bool,
    pending: Arc<AtomicBool>,
}

impl super::Service for Media {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        self.filter = filter_of(&ctx.settings);
        let mgr = wait(Manager::RequestAsync()?)?;
        let (a, b) = (self.pending.clone(), self.pending.clone());
        let t1 = mgr.CurrentSessionChanged(&TypedEventHandler::new(move |_: Ref<Manager>, _: Ref<CurrentSessionChangedEventArgs>| {
            nudge(&a);
            Ok(())
        }))?;
        let t2 = mgr.SessionsChanged(&TypedEventHandler::new(move |_: Ref<Manager>, _: Ref<SessionsChangedEventArgs>| {
            nudge(&b);
            Ok(())
        }))?;
        self.tokens = Some((t1, t2));
        self.mgr = Some(mgr);
        self.refresh();
        Ok(())
    }

    fn stop(&mut self) {
        self.sub = None;
        if let (Some(m), Some((a, b))) = (self.mgr.take(), self.tokens.take()) {
            let _ = m.RemoveCurrentSessionChanged(a);
            let _ = m.RemoveSessionsChanged(b);
        }
        if let Some(out) = &self.out
            && self.last.take().is_some()
        {
            out.send(Event::Media(None));
        }
    }

    fn settings_changed(&mut self, ctx: &ServiceCtx, paths: &[String]) {
        if crate::settings::touched(paths, "island.music_from") || crate::settings::touched(paths, "island.music_apps") {
            let f = filter_of(&ctx.settings);
            if f != self.filter {
                self.filter = f;
                self.refresh();
            }
        }
    }
}

impl Media {
    fn refresh(&mut self) {
        self.pending.store(false, Ordering::Release);
        let (Some(mgr), Some(out)) = (&self.mgr, &self.out) else { return };
        let session = pick(mgr, &self.filter);
        let app = session.as_ref().map(app_of);
        if self.sub.as_ref().map(|s| &s.app) != app.as_ref() {
            self.sub = None;
            if let (Some(s), Some(app)) = (&session, &app) {
                self.sub = subscribe(s, app.clone(), &self.pending).inspect_err(|e| crate::log_warn!("media: subscribe: {e}")).ok();
            }
            crate::log_info!("media: session {}", app.as_deref().unwrap_or("-"));
        }
        let app = app.unwrap_or_default();
        if self.icon.0 != app {
            let icon = app_icon(&app).inspect_err(|e| crate::log_info!("media: no icon for {app}: {e}")).ok().map(Arc::new);
            self.icon = (app.clone(), icon);
        }
        let state = session.and_then(|s| read(&s, app, &mut self.art, self.icon.1.clone()).ok());
        let changed = match (&self.last, &state) {
            (Some(a), Some(b)) => !a.same(b),
            (None, None) => false,
            _ => true,
        };
        if changed || !self.sent {
            self.sent = true;
            self.last = state.clone();
            out.send(Event::Media(state));
        }
    }
}

fn exec(s: &Session, c: Cmd) -> Result<()> {
    let _ = match c {
        Cmd::PlayPause => wait(s.TryTogglePlayPauseAsync()?)?,
        Cmd::Next => wait(s.TrySkipNextAsync()?)?,
        Cmd::Prev => wait(s.TrySkipPreviousAsync()?)?,
        Cmd::Seek(sec) => {
            let start = s.GetTimelineProperties()?.StartTime()?.duration;
            wait(s.TryChangePlaybackPositionAsync(start + (sec * 1e7) as i64)?)?
        }
    };
    Ok(())
}

fn now_filetime() -> i64 {
    let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
}

fn read(s: &Session, app: String, art: &mut (String, Option<Arc<Art>>), icon: Option<Arc<Art>>) -> Result<MediaState> {
    let props = wait(s.TryGetMediaPropertiesAsync()?)?;
    let info = s.GetPlaybackInfo()?;
    let playing = info.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let ctrl = info.Controls()?;
    let tl = s.GetTimelineProperties()?;
    let start = tl.StartTime()?.duration;
    let mut position = (tl.Position()?.duration - start) as f64 / 1e7;
    let duration = (tl.EndTime()?.duration - start).max(0) as f64 / 1e7;
    // Timeline positions are snapshots; advance by the time since the app last reported.
    let updated = tl.LastUpdatedTime()?.universal_time;
    let age = (now_filetime() - updated) as f64 / 1e7;
    if playing && updated > 0 && (0.0..86400.0).contains(&age) {
        position += age;
    }
    let (title, artist, album) = (props.Title()?.to_string_lossy(), props.Artist()?.to_string_lossy(), props.AlbumTitle()?.to_string_lossy());
    let key = format!("{app}|{title}|{artist}|{album}");
    // Some players publish the thumbnail a moment after the title: retry while we have none.
    if art.0 != key || art.1.is_none() {
        let a = props.Thumbnail().and_then(|t| load_art(&t)).ok().map(Arc::new);
        *art = (key, a);
    }
    Ok(MediaState {
        app,
        title,
        artist,
        album,
        playing,
        can_prev: ctrl.IsPreviousEnabled().unwrap_or(true),
        can_next: ctrl.IsNextEnabled().unwrap_or(true),
        position: if duration > 0.0 { position.clamp(0.0, duration) } else { position.max(0.0) },
        duration,
        sampled: Instant::now(),
        art: art.1.clone(),
        icon,
    })
}

fn load_art(r: &windows::Storage::Streams::IRandomAccessStreamReference) -> Result<Art> {
    use std::hash::{Hash, Hasher};
    unsafe {
        let stream = wait(r.OpenReadAsync()?)?;
        let istream: IStream = CreateStreamOverRandomAccessStream(&stream)?;
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = wic.CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 {
            return Err(Error::from(windows::Win32::Foundation::E_FAIL));
        }
        let k = (256.0 / w.max(h) as f32).min(1.0);
        let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut bgra = vec![0u8; (tw * th * 4) as usize];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut bgra)?;
        let n = (tw * th) as u64;
        let mut sum = [0u64; 3];
        for px in bgra.as_chunks::<4>().0 {
            sum[0] += px[2] as u64;
            sum[1] += px[1] as u64;
            sum[2] += px[0] as u64;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bgra.hash(&mut hasher);
        Ok(Art { w: tw, h: th, key: hasher.finish(), avg: sum.map(|s| (s / n) as u8), bgra })
    }
}

/// The source app's icon at 64 px: the Apps folder knows packaged apps and desktop apps with an explicit
/// AUMID; a bare "Player.exe" id is looked up as a running process (query-only access) and its exe icon.
fn app_icon(app: &str) -> Result<Art> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::UI::Shell::*;
    if app.is_empty() {
        return Err(Error::from(windows::Win32::Foundation::E_INVALIDARG));
    }
    unsafe {
        let item: IShellItemImageFactory = match SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, &HSTRING::from(app)) {
            Ok(i) => i,
            Err(e) => SHCreateItemFromParsingName(&HSTRING::from(exe_path(app).ok_or(e)?), None)?,
        };
        let hbm = item.GetImage(SIZE { cx: 64, cy: 64 }, SIIGBF_ICONONLY)?;
        let art = bitmap_art(hbm);
        let _ = DeleteObject(hbm.into());
        art
    }
}

/// Full path of a running process named `exe` (e.g. "Spotify.exe").
fn exe_path(exe: &str) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::Threading::*;
    if !exe.to_lowercase().ends_with(".exe") {
        return None;
    }
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more && found.is_none() {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(exe)
                && let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID)
            {
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                    found = Some(String::from_utf16_lossy(&buf[..len as usize]));
                }
                let _ = CloseHandle(h);
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// A 32-bit HBITMAP (shell icon) as premultiplied top-down BGRA.
fn bitmap_art(hbm: windows::Win32::Graphics::Gdi::HBITMAP) -> Result<Art> {
    use std::hash::{Hash, Hasher};
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbm.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
            return Err(Error::from(windows::Win32::Foundation::E_FAIL));
        }
        let (w, h) = (bm.bmWidth as u32, bm.bmHeight.unsigned_abs());
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbm, 0, h, Some(bgra.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 {
            return Err(Error::from(windows::Win32::Foundation::E_FAIL));
        }
        fix_alpha(&mut bgra);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bgra.hash(&mut hasher);
        Ok(Art { w, h, key: hasher.finish(), avg: [0; 3], bgra })
    }
}

/// Shell bitmaps come premultiplied, straight, or without alpha at all; make them premultiplied.
fn fix_alpha(bgra: &mut [u8]) {
    let px = bgra.as_chunks_mut::<4>().0;
    if px.iter().all(|p| p[3] == 0) {
        px.iter_mut().for_each(|p| p[3] = 255);
    } else if px.iter().any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        for p in px {
            for c in 0..3 {
                p[c] = (p[c] as u16 * p[3] as u16 / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_filter() {
        let apps = vec!["spotify".to_string(), " ".to_string()];
        assert!(allowed("Spotify.exe", MusicFrom::Only, &apps));
        assert!(allowed("SpotifyAB.SpotifyMusic_x!Spotify", MusicFrom::Only, &apps));
        assert!(!allowed("Chrome", MusicFrom::Only, &apps));
        assert!(allowed("Chrome", MusicFrom::AllBut, &apps));
        assert!(!allowed("spotify.exe", MusicFrom::AllBut, &apps));
        assert!(allowed("Chrome", MusicFrom::Every, &apps));
        assert!(allowed("Chrome", MusicFrom::Only, &[]));
    }

    #[test]
    fn alpha_is_premultiplied() {
        let mut no_alpha = [10, 20, 30, 0, 40, 50, 60, 0];
        fix_alpha(&mut no_alpha);
        assert_eq!(no_alpha, [10, 20, 30, 255, 40, 50, 60, 255]);
        let mut straight = [255, 255, 255, 128, 0, 0, 0, 0];
        fix_alpha(&mut straight);
        assert_eq!(straight, [128, 128, 128, 128, 0, 0, 0, 0]);
        let mut pre = [100, 100, 100, 128];
        fix_alpha(&mut pre);
        assert_eq!(pre, [100, 100, 100, 128]);
    }
}
