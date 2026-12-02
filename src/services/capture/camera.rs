//! Camera frames through Media Foundation: `IMFSourceReader` with its video processor converting to RGB32.
//! One thread per open camera; it exists only while a mirror is visible. Frames land in a shared buffer and
//! the UI thread is woken with `Event::Custom("camera.frame")` at most once per frame it has not consumed,
//! so redraws run at the camera's own rate. Reused by the Calls tab through `island::tabs::camera::Mirror`.

use crate::event::{Event, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::*;

/// The newest camera frame: opaque BGRA, top-down rows of `w * 4` bytes.
#[derive(Default)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    /// Bumped on every new frame.
    pub seq: u64,
}

#[derive(Default)]
struct Shared {
    frame: Mutex<Frame>,
    stop: AtomicBool,
    /// A `camera.frame` wake-up is queued and not consumed yet.
    pending: AtomicBool,
}

static DEVICE: Mutex<()> = Mutex::new(());

/// An open camera. Dropping it stops the capture thread (the device is released within one frame).
pub struct Camera {
    shared: Arc<Shared>,
}

impl Camera {
    /// Opens camera `link` (symbolic link; "" or unknown = the first one). Sends `camera.devices`
    /// ([[name, link], ...]) once, then `camera.frame` per frame, or `camera.error` (message).
    pub fn open(link: String, out: Sender) -> Camera {
        let shared = Arc::new(Shared::default());
        let sh = shared.clone();
        let spawned = std::thread::Builder::new().name("capture.camera".into()).spawn(move || {
            // One device user at a time: a closing camera (still in ReadSample) releases it first.
            let _device = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
            if sh.stop.load(Ordering::Relaxed) {
                return;
            }
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
            }
            if let Err(e) = run(&link, &sh, &out) {
                crate::log_warn!("camera: {e}");
                out.send(Event::Custom("camera.error", e.message().into()));
            }
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
        });
        if let Err(e) = spawned {
            crate::log_warn!("camera: thread not started: {e}");
        }
        Camera { shared }
    }

    /// Runs `f` on the newest frame and re-arms the wake-up.
    pub fn with_frame<R>(&self, f: impl FnOnce(&Frame) -> R) -> R {
        self.shared.pending.store(false, Ordering::Relaxed);
        let g = self.shared.frame.lock().unwrap_or_else(|e| e.into_inner());
        f(&g)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // Not joined: the thread notices within one ReadSample and releases the device on its way out.
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn devices() -> Result<Vec<(String, String, IMFActivate)>> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(|| Error::from(E_FAIL))?;
        attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut n) = (std::ptr::null_mut(), 0u32);
        MFEnumDeviceSources(&attrs, &mut list, &mut n)?;
        let mut out = Vec::new();
        if !list.is_null() {
            for a in std::slice::from_raw_parts_mut(list, n as usize).iter_mut().filter_map(Option::take) {
                let s = |key: &GUID| {
                    let (mut p, mut len) = (PWSTR::null(), 0u32);
                    a.GetAllocatedString(key, &mut p, &mut len).ok()?;
                    let v = p.to_string().ok();
                    CoTaskMemFree(Some(p.0 as _));
                    v
                };
                let name = s(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_default();
                let link = s(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK).unwrap_or_default();
                out.push((name, link, a));
            }
            CoTaskMemFree(Some(list as _));
        }
        Ok(out)
    }
}

/// Index of the native type to use: the smallest width >= 640 (a preview needs no more), else the largest.
pub fn pick_size(sizes: &[(u32, u32)]) -> Option<usize> {
    let ok = sizes.iter().enumerate().filter(|(_, s)| s.0 >= 640).min_by_key(|(_, s)| s.0 as u64 * s.1 as u64);
    ok.or_else(|| sizes.iter().enumerate().max_by_key(|(_, s)| s.0 as u64 * s.1 as u64)).map(|(i, _)| i)
}

fn run(link: &str, sh: &Shared, out: &Sender) -> Result<()> {
    let list = devices()?;
    out.send(Event::Custom("camera.devices", list.iter().map(|(n, l, _)| serde_json::json!([n, l])).collect()));
    let (_, _, act) = list.iter().find(|d| d.1 == link).or(list.first()).ok_or_else(|| Error::new(E_FAIL, "no camera"))?;
    unsafe {
        let source: IMFMediaSource = act.ActivateObject()?;
        let result = read(&source, sh, out);
        let _ = source.Shutdown();
        let _ = act.ShutdownObject();
        result
    }
}

unsafe fn read(source: &IMFMediaSource, sh: &Shared, out: &Sender) -> Result<()> {
    const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(|| Error::from(E_FAIL))?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(source, &attrs)?;
        // Native size first (a modest one), then ask the reader's processor for RGB32 at that size.
        let mut natives = Vec::new();
        while let Ok(t) = reader.GetNativeMediaType(STREAM, natives.len() as u32) {
            natives.push(t);
        }
        let sizes: Vec<(u32, u32)> = natives.iter().map(|t| t.GetUINT64(&MF_MT_FRAME_SIZE).map(|v| ((v >> 32) as u32, v as u32)).unwrap_or((0, 0))).collect();
        if let Some(i) = pick_size(&sizes) {
            let _ = reader.SetCurrentMediaType(STREAM, None, &natives[i]);
        }
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(STREAM, None, &t)?;
        let cur = reader.GetCurrentMediaType(STREAM)?;
        let size = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        // RGB without a stride attribute is bottom-up.
        let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(-((w * 4) as i32));
        let row = (w * 4) as usize;
        while !sh.stop.load(Ordering::Relaxed) {
            let (mut flags, mut sample) = (0u32, None);
            reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                return Err(Error::new(E_FAIL, "camera stream ended"));
            }
            let Some(sample) = sample else { continue };
            let buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut pitch) = (std::ptr::null_mut::<u8>(), 0i32);
            let two_d = buf.cast::<IMF2DBuffer>().ok();
            match &two_d {
                Some(b) => b.Lock2D(&mut p, &mut pitch)?,
                None => {
                    buf.Lock(&mut p, None, None)?;
                    pitch = stride;
                    if pitch < 0 {
                        p = p.add(row * (h as usize - 1));
                    }
                }
            }
            {
                let mut f = sh.frame.lock().unwrap_or_else(|e| e.into_inner());
                f.bgra.resize(row * h as usize, 0);
                for y in 0..h as usize {
                    let src = std::slice::from_raw_parts(p.offset(y as isize * pitch as isize), row);
                    f.bgra[y * row..(y + 1) * row].copy_from_slice(src);
                }
                f.bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|px| px[3] = 255);
                (f.w, f.h) = (w, h);
                f.seq += 1;
            }
            match &two_d {
                Some(b) => b.Unlock2D()?,
                None => buf.Unlock()?,
            }
            if !sh.pending.swap(true, Ordering::Relaxed) {
                out.send(Event::Custom("camera.frame", serde_json::Value::Null));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn picks_a_modest_preview_size() {
        assert_eq!(super::pick_size(&[(1920, 1080), (640, 480), (1280, 720), (320, 240)]), Some(1));
        assert_eq!(super::pick_size(&[(320, 240), (176, 144)]), Some(0));
        assert_eq!(super::pick_size(&[]), None);
    }
}
