//! Photos: a slideshow of `widgets.photos_folder` (next picture every 10 s, only while visible). Each
//! picture is decoded with WIC on a job thread at the size it is shown (cover crop, Fant scaling, EXIF
//! orientation applied). Pixels and the GPU bitmap are dropped when the widget is hidden.

use super::Widget;
use super::kit::{self, Job, Refresh};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Rect};
use crate::i18n::t;
use crate::settings::touched;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

const TAG: &str = "wb.photos";
const W: f32 = 164.0;
const H: f32 = 120.0;
const EXT: &[&str] = &["jpg", "jpeg", "png", "bmp", "gif", "tif", "tiff", "webp", "heic", "heif", "jxr", "avif"];

pub fn is_picture(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXT.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// EXIF orientation (1-8) -> WIC transform bits and whether width/height swap.
pub fn orientation(o: u16) -> (i32, bool) {
    use windows::Win32::Graphics::Imaging::*;
    let (r90, r180, r270, fh, fv) =
        (WICBitmapTransformRotate90.0, WICBitmapTransformRotate180.0, WICBitmapTransformRotate270.0, WICBitmapTransformFlipHorizontal.0, WICBitmapTransformFlipVertical.0);
    match o {
        2 => (fh, false),
        3 => (r180, false),
        4 => (fv, false),
        5 => (r90 | fh, true),
        6 => (r90, true),
        7 => (r270 | fh, true),
        8 => (r270, true),
        _ => (0, false),
    }
}

pub struct Pic {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

fn list(folder: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(folder.trim())
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| is_picture(p)).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Decodes `path` covering `tw` x `th` pixels.
fn decode(path: &std::path::Path, tw: u32, th: u32) -> windows::core::Result<Pic> {
    use windows::Win32::Foundation::{E_FAIL, GENERIC_READ};
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::{HSTRING, w};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = wic.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let mut exif = 1u16;
        if let Ok(q) = frame.GetMetadataQueryReader() {
            let mut pv = PROPVARIANT::default();
            for name in [w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")] {
                if q.GetMetadataByName(name, &mut pv).is_ok() {
                    if pv.Anonymous.Anonymous.vt.0 == 18 {
                        exif = pv.Anonymous.Anonymous.Anonymous.uiVal;
                    }
                    let _ = PropVariantClear(&mut pv);
                    break;
                }
            }
        }
        let (op, swap) = orientation(exif);
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 {
            return Err(E_FAIL.into());
        }
        let (rw, rh) = if swap { (h, w) } else { (w, h) };
        let k = (tw as f32 / rw as f32).max(th as f32 / rh as f32).min(1.0);
        let (sw, sh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeFant)?;
        let src: IWICBitmapSource = if op != 0 {
            let rot = wic.CreateBitmapFlipRotator()?;
            rot.Initialize(&scaler, WICBitmapTransformOptions(op))?;
            rot.into()
        } else {
            scaler.into()
        };
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (ow, oh) = if swap { (sh, sw) } else { (sw, sh) };
        let mut bgra = vec![0u8; (ow * oh * 4) as usize];
        conv.CopyPixels(std::ptr::null(), ow * 4, &mut bgra)?;
        Ok(Pic { w: ow, h: oh, bgra })
    }
}

type Loaded = (Arc<Vec<PathBuf>>, usize, Option<Pic>);

pub struct Photos {
    folder: String,
    files: Arc<Vec<PathBuf>>,
    index: usize,
    listed: bool,
    pic: Option<Pic>,
    bmp: Option<(u32, ID2D1Bitmap1)>,
    /// Pixels per DIP to decode for; `drawn_scale` = what the last draw saw.
    scale: f32,
    drawn_scale: Option<f32>,
    job: Job<Loaded>,
    refresh: Refresh,
}

impl Default for Photos {
    fn default() -> Self {
        Self {
            folder: String::new(),
            files: Arc::default(),
            index: 0,
            listed: false,
            pic: None,
            bmp: None,
            scale: 1.0,
            drawn_scale: None,
            job: Job::default(),
            refresh: Refresh::new(TAG, Duration::from_secs(10)),
        }
    }
}

impl Photos {
    /// Lists the folder (when `relist`) and decodes picture `index`.
    fn load(&mut self, ctx: &Ctx, relist: bool) {
        if self.folder.trim().is_empty() {
            return;
        }
        let (folder, files, index) = (self.folder.clone(), self.files.clone(), self.index);
        let (tw, th) = ((W * self.scale).ceil() as u32, (H * self.scale).ceil() as u32);
        self.job.run(ctx, TAG, move || {
            let files = if relist { Arc::new(list(&folder)) } else { files };
            let i = if files.is_empty() { 0 } else { index % files.len() };
            let pic = files.get(i).and_then(|p| {
                decode(p, tw, th).inspect_err(|e| crate::log_warn!("photos: {}: {e}", p.display())).ok()
            });
            (files, i, pic)
        });
    }
}

impl Widget for Photos {
    fn id(&self) -> &'static str {
        "photos"
    }
    fn name(&self) -> &'static str {
        "wb.photos"
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.folder = ctx.settings().widgets.photos_folder.clone();
        self.refresh.shown(ctx, visible);
        if self.drawn_scale.is_none() {
            // Until the first draw tells the monitor's scale, decode for the system DPI.
            self.scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
        }
        if visible {
            self.load(ctx, true);
        } else {
            // Release when hidden: nothing of the picture stays in memory.
            self.pic = None;
            self.bmp = None;
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Some((files, i, pic)) = self.job.take(ev, TAG) {
            self.files = files;
            self.index = i;
            self.listed = true;
            if self.refresh.visible {
                self.pic = pic;
                self.bmp = None;
            }
            ctx.request_frame();
        }
        if self.refresh.fired(ev) && self.files.len() > 1 {
            self.index = (self.index + 1) % self.files.len();
            self.load(ctx, false);
        }
        if let Event::SettingsChanged(p) = ev
            && touched(p, "widgets.photos_folder")
        {
            self.folder = ctx.settings().widgets.photos_folder.clone();
            self.files = Arc::default();
            self.index = 0;
            self.listed = false;
            self.pic = None;
            self.bmp = None;
            if self.refresh.visible {
                self.load(ctx, true);
            }
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        let (mut dx, mut dy) = (96.0f32, 96.0f32);
        unsafe { c.dc.GetDpi(&mut dx, &mut dy) };
        self.scale = (dx / 96.0).clamp(1.0, 4.0);
        self.drawn_scale = Some(self.scale);
        let generation = c.gpu.generation;
        if self.bmp.as_ref().is_none_or(|(g, _)| *g != generation)
            && let Some(p) = &self.pic
        {
            self.bmp = c.bitmap_from_bgra(p.w, p.h, &p.bgra).map(|b| (generation, b));
        }
        if let Some((_, b)) = &self.bmp {
            c.image(b, r, 8.0, alpha);
            return;
        }
        kit::caption(c, r, t("wb.photos"), alpha);
        let msg = if self.folder.trim().is_empty() {
            t("wb.photos.setup")
        } else if self.listed && self.files.is_empty() {
            t("wb.photos.empty")
        } else {
            t("wb.loading")
        };
        kit::status(c, r, msg, alpha);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_and_orientation() {
        assert!(is_picture(std::path::Path::new("a/B.JPG")));
        assert!(is_picture(std::path::Path::new("x.heic")));
        assert!(!is_picture(std::path::Path::new("notes.txt")));
        assert!(!is_picture(std::path::Path::new("jpg")));
        assert_eq!(orientation(1), (0, false));
        assert_eq!(orientation(6).1, true);
        assert_eq!(orientation(3).1, false);
        assert_eq!(orientation(99), (0, false));
    }
}
