//! Monitor capture with Windows.Graphics.Capture (screenshots and recording), PNG files through WIC, and the
//! known folders captures go to. Everything here runs on short-lived worker threads (COM MTA), never on the
//! UI thread; each capture makes its own D3D11 device and drops it when done.

use std::path::{Path, PathBuf};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Shell::{KF_FLAG_CREATE, SHGetKnownFolderPath};
use windows::core::*;

/// A hardware D3D11 device (BGRA, video support for the encoder) and its immediate context.
pub fn device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut d, mut c) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d),
            None,
            Some(&mut c),
        )?;
    }
    match (d, c) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(E_FAIL.into()),
    }
}

/// Every monitor with its rect (screen px), primary first.
pub fn monitors() -> Vec<(HMONITOR, RECT)> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<(HMONITOR, RECT, bool)>) };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(m, &mut mi) }.as_bool() {
            v.push((m, mi.rcMonitor, mi.dwFlags & 1 != 0));
        }
        TRUE
    }
    let mut v: Vec<(HMONITOR, RECT, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| (!m.2, m.1.left, m.1.top));
    v.into_iter().map(|(m, r, _)| (m, r)).collect()
}

/// A running capture of one monitor. Frames arrive in a free-threaded pool; `next_into` copies the newest.
pub struct Grab {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pub w: u32,
    pub h: u32,
}

impl Grab {
    pub fn monitor(device: &ID3D11Device, mon: HMONITOR, cursor: bool) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(mon)? };
        let size = item.Size()?;
        let dxgi: IDXGIDevice = device.cast()?;
        let d3d: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        // Windows 11 lets desktop apps drop the yellow frame; older builds refuse and keep it.
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        Ok(Self { pool, session, w: size.Width.max(1) as u32, h: size.Height.max(1) as u32 })
    }

    /// Copies the newest frame (if one arrived since the last call) into `dst` (same size, BGRA).
    pub fn next_into(&self, ctx: &ID3D11DeviceContext, dst: &ID3D11Texture2D) -> bool {
        let mut got = false;
        // Drain: only the newest frame matters.
        while let Ok(f) = self.pool.TryGetNextFrame() {
            let tex = f.Surface().and_then(|s| s.cast::<IDirect3DDxgiInterfaceAccess>()).and_then(|a| unsafe { a.GetInterface::<ID3D11Texture2D>() });
            if let Ok(tex) = tex {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                unsafe { tex.GetDesc(&mut d) };
                let b = D3D11_BOX { left: 0, top: 0, front: 0, right: d.Width.min(self.w), bottom: d.Height.min(self.h), back: 1 };
                unsafe { ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, &tex, 0, Some(&b)) };
                got = true;
            }
            let _ = f.Close();
        }
        got
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// A BGRA texture of `w` x `h`: GPU default (render/encode source) or CPU-readable staging.
pub fn texture(device: &ID3D11Device, w: u32, h: u32, staging: bool) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
        BindFlags: if staging { 0 } else { D3D11_BIND_SHADER_RESOURCE.0 as u32 },
        CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
    t.ok_or_else(|| E_FAIL.into())
}

/// Reads a staging texture into tightly packed, opaque BGRA rows (`w * 4` bytes each) of `out`.
pub fn read_staging(ctx: &ID3D11DeviceContext, tex: &ID3D11Texture2D, w: u32, h: u32, out: &mut Vec<u8>) -> Result<()> {
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { ctx.Map(tex, 0, D3D11_MAP_READ, 0, Some(&mut m))? };
    let row = (w * 4) as usize;
    out.resize(row * h as usize, 0);
    for y in 0..h as usize {
        let src = unsafe { std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), row) };
        out[y * row..(y + 1) * row].copy_from_slice(src);
    }
    unsafe { ctx.Unmap(tex, 0) };
    // The desktop is opaque; some drivers leave the alpha byte at 0.
    out.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    Ok(())
}

/// One still of monitor `mon` as opaque BGRA (waits up to 1.5 s for the first frame).
pub fn shot(mon: HMONITOR) -> Result<(u32, u32, Vec<u8>)> {
    let (dev, ctx) = device()?;
    let g = Grab::monitor(&dev, mon, false)?;
    let staging = texture(&dev, g.w, g.h, true)?;
    let t = std::time::Instant::now();
    while !g.next_into(&ctx, &staging) {
        if t.elapsed().as_millis() > 1500 {
            return Err(Error::new(E_FAIL, "no frame"));
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    let mut px = Vec::new();
    read_staging(&ctx, &staging, g.w, g.h, &mut px)?;
    Ok((g.w, g.h, px))
}

/// Writes opaque BGRA pixels as a PNG.
pub fn save_png(path: &Path, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut props) = (None, None);
        enc.CreateNewFrame(&mut frame, &mut props)?;
        let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
        frame.Initialize(props.as_ref())?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        if fmt == GUID_WICPixelFormat32bppBGRA {
            frame.WritePixels(h, w * 4, bgra)?;
        } else {
            // The encoder asked for something else (24bpp): convert through a WIC bitmap.
            let bmp = wic.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, bgra)?;
            frame.WriteSource(&bmp, std::ptr::null())?;
        }
        frame.Commit()?;
        enc.Commit()
    }
}

/// A known folder (created when missing), e.g. `FOLDERID_Screenshots`.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_CREATE, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

/// `dir\<stem> <stamp><suffix>.<ext>`, adding " (2)", " (3)"... when the name is taken.
pub fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let base = format!("{stem} {}", stamp());
    let mut p = dir.join(format!("{base}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{base} ({n}).{ext}"));
        n += 1;
    }
    p
}

/// Local time as "2026-12-02 14-03-22" (safe in file names).
pub fn stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}
