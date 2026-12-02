//! The video thread: its own D3D11 device (video support, multithread protected) shared with Media
//! Foundation through a DXGI device manager, an `IMFMediaEngine` in frame-server mode decoding on the GPU,
//! a D2D colour-matrix effect and one composition swapchain per monitor window.
//!
//! It runs only while the wallpaper is attached. Playing: one wake per vblank, a present only when the
//! engine has a new frame. Paused: blocked on an event, no wakeups. Dropping `Player` ends the thread and
//! releases the decoder, device and swapchains.

use crate::event::{Event, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::{Common::*, *};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::core::*;

/// One monitor window to fill (physical px).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Target {
    pub hwnd: isize,
    pub w: u32,
    pub h: u32,
}

/// What the UI thread wants; the thread applies the difference.
#[derive(Clone, Default, PartialEq)]
pub struct Want {
    pub targets: Vec<Target>,
    /// Per target: the desktop there is visible (covered ones are not drawn).
    pub visible: Vec<bool>,
    pub video: String,
    pub matrix: Option<[f32; 20]>,
    pub play: bool,
    quit: bool,
}

struct Shared {
    want: Mutex<(u64, Want)>,
    /// Auto-reset event (as isize: HANDLE is not Send) that wakes a paused thread.
    wake: isize,
}

pub struct Player {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub fn start(want: Want, out: Sender) -> Option<Self> {
        let wake = unsafe { CreateEventW(None, false, false, None) }.ok()?;
        let shared = Arc::new(Shared { want: Mutex::new((1, want)), wake: wake.0 as isize });
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("wallpaper".into()).spawn(move || run(&s, out)).ok()?;
        Some(Self { shared, thread: Some(thread) })
    }

    /// Changes what the thread should do (a no-op when nothing differs).
    pub fn set(&self, f: impl FnOnce(&mut Want)) {
        let mut g = self.shared.want.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.1.clone();
        f(&mut g.1);
        if g.1 != before {
            g.0 += 1;
            drop(g);
            unsafe {
                let _ = SetEvent(HANDLE(self.shared.wake as _));
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.set(|w| w.quit = true);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = CloseHandle(HANDLE(self.shared.wake as _));
        }
    }
}

#[implement(IMFMediaEngineNotify)]
struct Notify {
    out: Sender,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _p1: usize, p2: u32) -> Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            crate::log_warn!("wallpaper: media engine error 0x{p2:08X}");
            self.out.send(Event::Custom("wallpaper.error", serde_json::Value::Null));
        }
        Ok(())
    }
}

struct Out {
    target: Target,
    swap: IDXGISwapChain1,
    _comp: IDCompositionTarget,
    _visual: IDCompositionVisual,
    bmp: ID2D1Bitmap1,
    /// Needs a draw even without a new video frame (new, or uncovered again).
    dirty: bool,
}

struct Render {
    d3d: ID3D11Device,
    dc: ID2D1DeviceContext,
    dcomp: IDCompositionDevice,
    vblank: Option<IDXGIOutput>,
    engine: IMFMediaEngine,
    _manager: IMFDXGIDeviceManager,
    effect: ID2D1Effect,
    /// The decoded frame (native size) and its D2D view.
    frame: Option<(u32, u32, ID3D11Texture2D, ID2D1Bitmap1)>,
    outs: Vec<Out>,
    have: Want,
}

fn run(s: &Shared, out: Sender) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            crate::log_warn!("wallpaper: Media Foundation is not available");
            out.send(Event::Custom("wallpaper.error", serde_json::Value::Null));
            CoUninitialize();
            return;
        }
    }
    let mut r: Option<Render> = None;
    let mut seen = 0;
    let mut fails = 0u32;
    loop {
        let (stamp, want) = {
            let g = s.want.lock().unwrap_or_else(|e| e.into_inner());
            (g.0, g.1.clone())
        };
        if want.quit {
            break;
        }
        let changed = stamp != seen;
        seen = stamp;
        if r.is_none() {
            match Render::new(&out) {
                Ok(n) => r = Some(n),
                Err(e) => {
                    crate::log_warn!("wallpaper: video device failed ({e})");
                    give_up_or_wait(s, &out, &mut fails);
                    continue;
                }
            }
        }
        let Some(rr) = r.as_mut() else { continue };
        let step = (|| -> Result<()> {
            if changed {
                rr.apply(&want)?;
            }
            if want.play && want.visible.iter().any(|&v| v) {
                rr.wait_vblank();
                rr.frame()
            } else {
                // Paused or every monitor covered: sleep until the UI thread changes something.
                if rr.outs.iter().any(|o| o.dirty) {
                    rr.frame()?;
                }
                wait(s, INFINITE);
                Ok(())
            }
        })();
        match step {
            Ok(()) => fails = 0,
            Err(e) => {
                crate::log_warn!("wallpaper: render failed ({e}); rebuilding");
                r = None;
                seen = 0; // re-apply everything on the new device
                give_up_or_wait(s, &out, &mut fails);
            }
        }
    }
    drop(r);
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}

/// After a failed device build or frame: retry in a second, but after three failures in a row report
/// `wallpaper.error` and sleep until the UI thread changes something (no endless device re-creation).
fn give_up_or_wait(s: &Shared, out: &Sender, fails: &mut u32) {
    *fails += 1;
    if *fails >= 3 {
        out.send(Event::Custom("wallpaper.error", serde_json::Value::Null));
        wait(s, INFINITE);
    } else {
        wait(s, 1000);
    }
}

fn wait(s: &Shared, ms: u32) {
    unsafe {
        WaitForSingleObject(HANDLE(s.wake as _), ms);
    }
}

impl Render {
    fn new(out: &Sender) -> Result<Self> {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d: ID3D11Device = d3d.ok_or_else(|| Error::from(E_FAIL))?;
            // Media Foundation decodes on its own threads with this device.
            let mt: ID3D11Multithread = d3d.GetImmediateContext()?.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            let dxgi: IDXGIDevice = d3d.cast()?;
            let vblank = dxgi.GetAdapter().and_then(|a| a.EnumOutputs(0)).ok();
            let d2f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = d2f.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetDpi(96.0, 96.0);
            let effect = dc.CreateEffect(&CLSID_D2D1ColorMatrix)?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| Error::from(E_FAIL))?;
            manager.ResetDevice(&d3d, token)?;
            let mut attr = None;
            MFCreateAttributes(&mut attr, 3)?;
            let attr = attr.ok_or_else(|| Error::from(E_FAIL))?;
            let notify: IMFMediaEngineNotify = Notify { out: out.clone() }.into();
            attr.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
            attr.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attr.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attr)?;
            engine.SetMuted(true)?;
            engine.SetLoop(true)?;
            engine.SetAutoPlay(false)?;
            Ok(Self { d3d, dc, dcomp, vblank, engine, _manager: manager, effect, frame: None, outs: Vec::new(), have: Want::default() })
        }
    }

    fn apply(&mut self, w: &Want) -> Result<()> {
        unsafe {
            if w.targets != self.have.targets {
                self.outs.clear();
                for &t in &w.targets {
                    self.outs.push(self.output(t)?);
                }
                self.dcomp.Commit()?;
            }
            // Uncovered again: draw the current frame even while paused.
            for (i, (o, &v)) in self.outs.iter_mut().zip(&w.visible).enumerate() {
                o.dirty |= v && !self.have.visible.get(i).copied().unwrap_or(false);
            }
            if w.video != self.have.video {
                self.frame = None;
                self.engine.SetSource(&BSTR::from(w.video.as_str()))?;
            }
            if w.matrix != self.have.matrix {
                if let Some(m) = &w.matrix {
                    let bytes = std::slice::from_raw_parts(m.as_ptr() as *const u8, size_of_val(m));
                    self.effect.SetValue(D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, bytes)?;
                }
                self.outs.iter_mut().for_each(|o| o.dirty = true);
            }
            let playing = !self.engine.IsPaused().as_bool();
            let play = w.play && w.visible.iter().any(|&v| v);
            if play && !playing {
                self.engine.Play()?;
            } else if !play && playing {
                self.engine.Pause()?;
            }
            self.have = w.clone();
            Ok(())
        }
    }

    fn output(&self, t: Target) -> Result<Out> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: t.w.max(1),
                Height: t.h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let factory: IDXGIFactory2 = self.d3d.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            let swap = factory.CreateSwapChainForComposition(&self.d3d, &desc, None)?;
            let comp = self.dcomp.CreateTargetForHwnd(HWND(t.hwnd as _), true)?;
            let visual = self.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            comp.SetRoot(&visual)?;
            let surface: IDXGISurface = swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bmp = self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            Ok(Out { target: t, swap, _comp: comp, _visual: visual, bmp, dirty: true })
        }
    }

    fn wait_vblank(&self) {
        match &self.vblank {
            Some(o) if unsafe { o.WaitForVBlank() }.is_ok() => {}
            _ => std::thread::sleep(std::time::Duration::from_millis(16)),
        }
    }

    /// Pulls a new decoded frame if there is one and draws the monitors that need it.
    fn frame(&mut self) -> Result<()> {
        unsafe {
            let mut pts = 0i64;
            // S_FALSE = no new frame (the generated wrapper maps it to Ok, so call the vtable).
            let hr = (Interface::vtable(&self.engine).OnVideoStreamTick)(Interface::as_raw(&self.engine), &mut pts);
            let fresh = hr == S_OK && self.transfer().is_ok();
            let Some((vw, vh, _, bmp)) = self.frame.as_ref() else { return Ok(()) };
            let image: ID2D1Image = if self.have.matrix.is_some() {
                self.effect.SetInput(0, bmp, false);
                self.effect.GetOutput()?
            } else {
                bmp.cast()?
            };
            for (i, o) in self.outs.iter_mut().enumerate() {
                if !self.have.visible.get(i).copied().unwrap_or(false) || !(fresh || o.dirty) {
                    continue;
                }
                let (s, dx, dy) = super::policy::cover(*vw as f32, *vh as f32, o.target.w as f32, o.target.h as f32);
                self.dc.SetTarget(&o.bmp);
                self.dc.BeginDraw();
                self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
                self.dc.SetTransform(&windows_numerics::Matrix3x2 { m11: s, m12: 0.0, m21: 0.0, m22: s, m31: dx, m32: dy });
                self.dc.DrawImage(&image, None, None, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                self.dc.SetTransform(&windows_numerics::Matrix3x2::identity());
                let r = self.dc.EndDraw(None, None);
                self.dc.SetTarget(None::<&ID2D1Image>);
                r?;
                o.swap.Present(0, DXGI_PRESENT(0)).ok()?;
                o.dirty = false;
            }
            Ok(())
        }
    }

    /// Copies the engine's current frame into our texture (re-created when the video size changes).
    fn transfer(&mut self) -> Result<()> {
        unsafe {
            let (mut w, mut h) = (0u32, 0u32);
            self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
            if w == 0 || h == 0 {
                return Err(Error::from(E_FAIL));
            }
            if self.frame.as_ref().is_none_or(|f| (f.0, f.1) != (w, h)) {
                self.frame = None;
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    ..Default::default()
                };
                let mut tex = None;
                self.d3d.CreateTexture2D(&desc, None, Some(&mut tex))?;
                let tex = tex.ok_or_else(|| Error::from(E_FAIL))?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                let bmp = self.dc.CreateBitmapFromDxgiSurface(&tex.cast::<IDXGISurface>()?, Some(&props))?;
                self.frame = Some((w, h, tex, bmp));
            }
            let Some((_, _, tex, _)) = &self.frame else { return Ok(()) };
            let dst = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            self.engine.TransferVideoFrame(tex, None, &dst, None)
        }
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}
