//! Notification mirror: reads Windows' own notification list through `UserNotificationListener` (the user
//! grants access once; Settings > Privacy > Notifications). Event-driven: `NotificationChanged` only queues
//! a call on the service thread, which reads the new toast (app name, AUMID, logo, text) and hands it to the
//! UI thread through [`drain`] + `Event::Custom(WAKE)` (logos are pixels, so they do not ride in JSON).
//! Some Windows builds refuse the change event for unpackaged apps; then the list is only re-read while the
//! notifications tab is visible ([`refresh`], from the tab's timer) and nothing runs in the background.

use super::{ServiceCtx, call};
use crate::event::{Art, Event, Sender};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Foundation::{Size, TypedEventHandler};
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::UI::Notifications::Management::*;
use windows::UI::Notifications::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream};
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;
use windows::core::*;
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

pub const ID: &str = "notifications";
/// `Event::Custom` name sent when [`drain`] has something.
pub const WAKE: &str = "notifications.inbox";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Access {
    #[default]
    Unknown,
    /// Live: new notifications arrive as they are posted.
    Allowed,
    /// Allowed, but the change event is unavailable: the tab re-reads the list while visible.
    Polling,
    Denied,
}

/// One toast from another app.
pub struct Note {
    pub app: String,
    pub aumid: String,
    pub title: String,
    pub body: String,
    /// Posted at (unix seconds).
    pub at: u64,
    pub logo: Option<Arc<Art>>,
    /// Arrived just now (may show on the island); false for toasts that were already there.
    pub fresh: bool,
}

pub enum Msg {
    Note(Note),
    Access(Access),
}

static INBOX: Mutex<Vec<Msg>> = Mutex::new(Vec::new());

/// UI thread: takes what the service produced since the last call.
pub fn drain() -> Vec<Msg> {
    std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Re-reads the list (polling fallback; only called while the tab is visible).
pub fn refresh() {
    call::<Notifications>(ID, |n| n.sync());
}

fn wait<T: RuntimeType + 'static>(op: IAsyncOperation<T>) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    op.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = tx.try_send(());
        Ok(())
    }))?;
    if rx.recv_timeout(Duration::from_secs(3)).is_err() {
        let _ = op.Cancel();
        return Err(Error::from(windows::Win32::Foundation::ERROR_TIMEOUT.to_hresult()));
    }
    op.GetResults()
}

#[derive(Default)]
pub struct Notifications {
    out: Option<Sender>,
    listener: Option<UserNotificationListener>,
    token: Option<i64>,
    seen: HashSet<u32>,
    logos: HashMap<String, Option<Arc<Art>>>,
}

impl super::Service for Notifications {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        // Unavailable (older builds, policy): the tab explains where access is granted.
        self.listen().inspect_err(|_| self.post(Msg::Access(Access::Denied)))
    }

    fn stop(&mut self) {
        if let (Some(l), Some(t)) = (&self.listener, self.token.take()) {
            let _ = l.RemoveNotificationChanged(t);
        }
        self.listener = None;
        self.logos.clear();
    }
}

impl Notifications {
    fn listen(&mut self) -> Result<()> {
        let l = UserNotificationListener::Current()?;
        let mut st = l.GetAccessStatus()?;
        if st == UserNotificationListenerAccessStatus::Unspecified {
            st = wait(l.RequestAccessAsync()?)?;
        }
        if st != UserNotificationListenerAccessStatus::Allowed {
            self.post(Msg::Access(Access::Denied));
            return Ok(());
        }
        let handler = TypedEventHandler::new(|_: Ref<UserNotificationListener>, args: Ref<UserNotificationChangedEventArgs>| {
            let a = args.ok()?;
            if a.ChangeKind()? == UserNotificationChangedKind::Added {
                let id = a.UserNotificationId()?;
                call::<Notifications>(ID, move |n| n.added(id));
            }
            Ok(())
        });
        self.token = l.NotificationChanged(&handler).inspect_err(|e| crate::log_warn!("notifications: no change event ({e}), polling while visible")).ok();
        self.listener = Some(l);
        self.post(Msg::Access(if self.token.is_some() { Access::Allowed } else { Access::Polling }));
        self.sync();
        Ok(())
    }

    fn post(&self, m: Msg) {
        INBOX.lock().unwrap_or_else(|e| e.into_inner()).push(m);
        if let Some(out) = &self.out {
            out.send(Event::Custom(WAKE, serde_json::Value::Null));
        }
    }

    fn added(&mut self, id: u32) {
        let Some(l) = &self.listener else { return };
        if !self.seen.insert(id) {
            return;
        }
        match l.GetNotification(id).and_then(|n| self.read(&n, true)) {
            Ok(n) => self.post(Msg::Note(n)),
            Err(e) => crate::log_warn!("notifications: read {id}: {e}"),
        }
    }

    /// Lists every toast and posts the ones not seen yet (quietly: they are not new to the user).
    fn sync(&mut self) {
        let Some(l) = self.listener.clone() else { return };
        let list = match l.GetNotificationsAsync(NotificationKinds::Toast).and_then(wait) {
            Ok(v) => v,
            Err(e) => return crate::log_warn!("notifications: list: {e}"),
        };
        let mut notes: Vec<Note> = Vec::new();
        for n in list {
            let Ok(id) = n.Id() else { continue };
            if self.seen.insert(id)
                && let Ok(note) = self.read(&n, false)
            {
                notes.push(note);
            }
        }
        // Oldest first, so the tab ends up newest-first.
        notes.sort_by_key(|n| n.at);
        for n in notes {
            self.post(Msg::Note(n));
        }
    }

    fn read(&mut self, n: &UserNotification, fresh: bool) -> Result<Note> {
        let info = n.AppInfo()?;
        let disp = info.DisplayInfo()?;
        let aumid = info.AppUserModelId()?.to_string_lossy();
        let logo = self
            .logos
            .entry(aumid.clone())
            .or_insert_with(|| disp.GetLogo(Size { Width: 64.0, Height: 64.0 }).and_then(|r| decode(&r, 64)).ok().map(Arc::new))
            .clone();
        let texts: Vec<String> = n
            .Notification()?
            .Visual()?
            .GetBinding(&KnownNotificationBindings::ToastGeneric()?)?
            .GetTextElements()?
            .into_iter()
            .filter_map(|t| t.Text().ok().map(|h| h.to_string_lossy().trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect();
        // 100 ns ticks since 1601 -> unix seconds.
        let at = (n.CreationTime()?.universal_time - 116_444_736_000_000_000).max(0) as u64 / 10_000_000;
        Ok(Note {
            app: disp.DisplayName()?.to_string_lossy(),
            aumid,
            title: texts.first().cloned().unwrap_or_default(),
            body: texts.get(1..).map(|t| t.join(" · ")).unwrap_or_default(),
            at,
            logo,
            fresh,
        })
    }
}

/// Decodes a WinRT image stream to premultiplied BGRA, at most `max` px on the long side.
fn decode(r: &RandomAccessStreamReference, max: u32) -> Result<Art> {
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
        let k = (max as f32 / w.max(h) as f32).min(1.0);
        let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut bgra = vec![0u8; (tw * th * 4) as usize];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut bgra)?;
        Ok(art(tw, th, bgra))
    }
}

/// Wraps premultiplied BGRA pixels (cache key = content hash).
pub fn art(w: u32, h: u32, bgra: Vec<u8>) -> Art {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bgra.hash(&mut hasher);
    Art { w, h, key: hasher.finish(), avg: [0; 3], bgra }
}
