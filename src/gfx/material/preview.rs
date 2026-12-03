//! Offscreen preview of the surfaces: renders the real material code over test backdrops into PNG files,
//! with no window and no screen capture. Run it on demand:
//!
//! `cargo test glass_preview -- --ignored --nocapture` (one test per run: a second GPU test in the same
//! process can crash the test binary)
//!
//! PNGs land in `target/surface-preview/`. Backdrops: a colourful photo-like gradient with text and sharp
//! lines, a white page with black text, a dark desktop, and a Windows wallpaper when one is installed
//! (opened read-only). Shapes: the resting pill (floating and as a notch), a mid-morph shape and the open
//! card, at 100 % and 200 %.

use super::{Backdrop, Material, glass, make};
use crate::gfx::draw::{Canvas, Color, Edge, Font, Rect};
use crate::gfx::{Gpu, controls};
use crate::settings::{Settings, Shape, Surface};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

/// Sheet size, DIPs: a strip of "screen" holding the shapes.
const SHEET: (f32, f32) = (760.0, 470.0);

fn out_dir() -> PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("surface-preview");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn gpu() -> Gpu {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    Gpu::new(false, 1).or_else(|_| Gpu::new(true, 1)).expect("a D3D11 device")
}

fn target(gpu: &Gpu, w: u32, h: u32, dpi: f32, opts: D2D1_BITMAP_OPTIONS) -> ID2D1Bitmap1 {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: dpi,
        dpiY: dpi,
        bitmapOptions: opts,
        ..Default::default()
    };
    unsafe { gpu.dc.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).expect("bitmap") }
}

/// Draws into a new `w` x `h` px bitmap at `dpi`.
fn render(gpu: &Gpu, w: u32, h: u32, dpi: f32, f: impl FnOnce(&mut Canvas)) -> ID2D1Bitmap1 {
    let bmp = target(gpu, w, h, dpi, D2D1_BITMAP_OPTIONS_TARGET);
    draw_into(gpu, &bmp, dpi, f);
    bmp
}

/// Clears `bmp` to black and draws into it.
fn draw_into(gpu: &Gpu, bmp: &ID2D1Bitmap1, dpi: f32, f: impl FnOnce(&mut Canvas)) {
    unsafe {
        gpu.dc.SetTarget(bmp);
        gpu.dc.SetDpi(dpi, dpi);
        gpu.dc.BeginDraw();
        gpu.dc.SetTransform(&Matrix3x2::identity());
        gpu.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
        let mut c = Canvas::new(gpu, make(&Settings::default()).palette(), 0.0);
        f(&mut c);
        gpu.dc.EndDraw(None, None).expect("EndDraw");
        gpu.dc.SetTarget(None::<&ID2D1Image>);
    }
}

fn save(gpu: &Gpu, bmp: &ID2D1Bitmap1, name: &str) -> PathBuf {
    let s = unsafe { bmp.GetPixelSize() };
    save_crop(gpu, bmp, D2D_RECT_U { left: 0, top: 0, right: s.width, bottom: s.height }, name)
}

/// Saves the `r` (px) part of `bmp`.
fn save_crop(gpu: &Gpu, bmp: &ID2D1Bitmap1, r: D2D_RECT_U, name: &str) -> PathBuf {
    unsafe {
        let s = D2D_SIZE_U { width: r.right - r.left, height: r.bottom - r.top };
        let cpu = target(gpu, s.width, s.height, 96.0, D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
        cpu.CopyFromBitmap(None, bmp, Some(&r)).expect("copy");
        let m = cpu.Map(D2D1_MAP_OPTIONS_READ).expect("map");
        let mut px = Vec::with_capacity((s.width * s.height * 4) as usize);
        for y in 0..s.height {
            let row = std::slice::from_raw_parts(m.bits.add((y * m.pitch) as usize), (s.width * 4) as usize);
            px.extend_from_slice(row);
        }
        let _ = cpu.Unmap();
        // Opaque for viewing.
        for p in px.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        let path = out_dir().join(name);
        crate::services::capture::screen::save_png(&path, s.width, s.height, &px).expect("png");
        path
    }
}

/// Test backdrops as bitmaps of the whole sheet at `dpi`.
fn backdrops(gpu: &Gpu, dpi: f32) -> Vec<(&'static str, ID2D1Bitmap1)> {
    let k = dpi / 96.0;
    let (w, h) = ((SHEET.0 * k) as u32, (SHEET.1 * k) as u32);
    let mut v = Vec::new();
    v.push((
        "photo",
        render(gpu, w, h, dpi, |c| {
            let r = Rect::new(0.0, 0.0, SHEET.0, SHEET.1);
            if let Some(br) = c.linear((0.0, 0.0), (SHEET.0, SHEET.1), &[(0.0, Color::rgb(0x1d4e89)), (0.45, Color::rgb(0xd1495b)), (1.0, Color::rgb(0xedae49))]) {
                unsafe { c.dc.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: r.w, bottom: r.h }, &br) };
            }
            for (i, col) in [0x00798c, 0xf6f7eb, 0x30638e, 0xffd166, 0x06d6a0].iter().enumerate() {
                let x = 60.0 + i as f32 * 150.0;
                c.fill_circle(x, 120.0 + (i as f32 * 1.7).sin() * 70.0, 46.0, Color::rgb(*col).alpha(0.85));
            }
            for i in 0..40 {
                let x = i as f32 * 20.0;
                c.line(x, 0.0, x + 160.0, SHEET.1, 1.5, Color::WHITE.alpha(0.55));
            }
            for i in 0..12 {
                c.line(0.0, 30.0 + i as f32 * 38.0, SHEET.0, 30.0 + i as f32 * 38.0, 1.0, Color::BLACK.alpha(0.5));
            }
            for (i, t) in ["Sunset over the bay", "Photos 2026", "Weekly report.xlsx", "The quick brown fox jumps"].iter().enumerate() {
                c.text(t, Rect::new(20.0 + i as f32 * 60.0, 8.0 + i as f32 * 110.0, 600.0, 40.0), Font::ui(26.0).semibold(), Color::WHITE);
            }
        }),
    ));
    v.push((
        "page",
        render(gpu, w, h, dpi, |c| {
            c.fill_rect(Rect::new(0.0, 0.0, SHEET.0, SHEET.1), Color::WHITE);
            c.fill_rect(Rect::new(0.0, 0.0, SHEET.0, 34.0), Color::rgb(0xf3f3f3));
            for i in 0..22 {
                let y = 44.0 + i as f32 * 19.0;
                c.text("Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore", Rect::new(16.0, y, SHEET.0, 18.0), Font::ui(13.0), Color::rgb(0x111111));
            }
            c.fill_rect(Rect::new(500.0, 250.0, 200.0, 120.0), Color::rgb(0x0078d4));
        }),
    ));
    v.push((
        "dark",
        render(gpu, w, h, dpi, |c| {
            if let Some(br) = c.linear((0.0, 0.0), (0.0, SHEET.1), &[(0.0, Color::rgb(0x101418)), (1.0, Color::rgb(0x1e2530))]) {
                unsafe { c.dc.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: SHEET.0, bottom: SHEET.1 }, &br) };
            }
            for (i, t) in ["This PC", "Recycle Bin", "Projects", "notes.txt"].iter().enumerate() {
                let y = 20.0 + i as f32 * 100.0;
                c.fill_rrect(Rect::new(24.0, y, 44.0, 44.0), 6.0, Color::rgb(0x3a7bd5));
                c.text(t, Rect::new(8.0, y + 48.0, 80.0, 20.0), Font::ui(12.0).center(), Color::WHITE);
            }
            c.fill_rrect(Rect::new(420.0, 300.0, 300.0, 140.0), 8.0, Color::rgb(0x2b2b2b));
            c.text("Terminal", Rect::new(436.0, 310.0, 200.0, 20.0), Font::ui(12.0), Color::WHITE.alpha(0.8));
        }),
    ));
    // A Windows wallpaper, when present (read-only).
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    for rel in ["Web\\Wallpaper\\ThemeA\\img20.jpg", "Web\\Wallpaper\\Windows\\img0.jpg"] {
        let p = Path::new(&win).join(rel);
        if let Some(b) = wallpaper(gpu, &p, w, h, dpi) {
            v.push(("wallpaper", b));
            break;
        }
    }
    v
}

fn wallpaper(gpu: &Gpu, path: &Path, w: u32, h: u32, dpi: f32) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    unsafe {
        let wic = &gpu.wic;
        let dec = wic.CreateDecoderFromFilename(&windows::core::HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let src = gpu.dc.CreateBitmapFromWicBitmap(&conv, None).ok()?;
        let s = src.GetSize();
        Some(render(gpu, w, h, dpi, |c| {
            // Cover the sheet with the upper middle of the picture.
            let k = (SHEET.0 / s.width).max(SHEET.1 / s.height) * 1.6;
            let (dw, dh) = (s.width * k, s.height * k);
            let dst = D2D_RECT_F { left: (SHEET.0 - dw) / 2.0, top: -dh * 0.2, right: (SHEET.0 + dw) / 2.0, bottom: dh * 0.8 };
            c.dc.DrawBitmap(&src, Some(&dst), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }))
    }
}

/// One shape on the sheet.
struct Spot {
    body: Rect,
    radius: f32,
    notch: bool,
    card: bool,
}

fn spots() -> Vec<Spot> {
    vec![
        // Notch hanging from the top edge, resting size.
        Spot { body: Rect::new(40.0, 0.0, 212.0, 36.0), radius: 18.0, notch: true, card: false },
        // Floating pill, resting size.
        Spot { body: Rect::new(470.0, 6.0, 212.0, 36.0), radius: 18.0, notch: false, card: false },
        // Mid-morph.
        Spot { body: Rect::new(24.0, 90.0, 300.0, 110.0), radius: 25.0, notch: false, card: false },
        // Open card.
        Spot { body: Rect::new(350.0, 70.0, 390.0, 380.0), radius: 32.0, notch: false, card: true },
        // A wide, short pill (HUD) over the lower half.
        Spot { body: Rect::new(24.0, 260.0, 300.0, 44.0), radius: 22.0, notch: false, card: false },
    ]
}

/// Content on a shape, like the island draws it (white text on dark surfaces).
fn content(c: &mut Canvas, s: &Spot, oled_tiles: bool) {
    let p = c.pal;
    let b = s.body;
    if !s.card {
        let mid = b.cy();
        c.icon('\u{E8D6}', Rect::new(b.x + 10.0, mid - 12.0, 24.0, 24.0), 15.0, p.fg);
        c.text("Now playing", Rect::new(b.x + 40.0, mid - 10.0, b.w - 90.0, 20.0), Font::ui(13.0).semibold(), p.fg);
        c.text("3:24", Rect::new(b.r() - 52.0, mid - 9.0, 40.0, 18.0), Font::mono(12.0).right(), p.fg2);
        return;
    }
    let x = b.x + 22.0;
    for (i, g) in ['\u{E8D6}', '\u{E774}', '\u{EA8F}', '\u{E8B7}', '\u{E713}'].iter().enumerate() {
        let r = Rect::new(b.cx() - 110.0 + i as f32 * 46.0, b.y + 8.0, 36.0, 32.0);
        c.icon(*g, r, 16.0, if i == 0 { p.fg } else { p.fg2 });
    }
    c.fill_rrect(Rect::new(x, b.y + 56.0, 96.0, 96.0), 14.0, if p.oled { Color::BLACK } else { Color::rgb(0xd1495b) });
    if p.oled {
        c.stroke_rrect(Rect::new(x + 0.5, b.y + 56.5, 95.0, 95.0), 14.0, p.hairline, 1.0);
    }
    c.text("Lightwave", Rect::new(x + 112.0, b.y + 70.0, 220.0, 26.0), Font::ui(20.0).semibold(), p.fg);
    c.text("The Artists", Rect::new(x + 112.0, b.y + 98.0, 220.0, 20.0), Font::ui(14.0), p.accent);
    c.text("Album name, 2026", Rect::new(x + 112.0, b.y + 120.0, 220.0, 20.0), Font::ui(12.0), p.fg2);
    let mut sl = controls::Slider::new("progress", 0.4);
    sl.draw(c, Rect::new(x, b.y + 166.0, b.w - 44.0, 28.0), 1.0);
    c.text("1:23", Rect::new(x, b.y + 194.0, 60.0, 16.0), Font::mono(11.0), p.fg3);
    // Tiles, like the controls / widgets tabs.
    for i in 0..3 {
        let r = Rect::new(x + i as f32 * 118.0, b.y + 226.0, 108.0, 64.0);
        if oled_tiles {
            crate::widgets::panel(c, r, 1.0);
        } else {
            c.fill_rrect(r, 8.0, p.control);
        }
        c.icon(['\u{E701}', '\u{E702}', '\u{E706}'][i], Rect::new(r.x + 8.0, r.y + 8.0, 24.0, 24.0), 16.0, p.fg);
        c.text(["Wi-Fi", "Bluetooth", "Night light"][i], Rect::new(r.x + 10.0, r.y + 38.0, r.w - 14.0, 18.0), Font::ui(12.0), p.fg2);
    }
    let mut t = controls::Toggle::new("t", true);
    t.draw(c, Rect::new(x, b.y + 306.0, 60.0, 28.0), 1.0);
    c.text("Secondary text sits here", Rect::new(x + 70.0, b.y + 310.0, 260.0, 20.0), Font::ui(13.0), p.fg2);
}

/// Renders `mat` on every spot over `bg` (or black) and saves it.
fn sheet(gpu: &Gpu, mat: &mut dyn Material, bg: Option<&ID2D1Bitmap1>, dpi: f32, name: &str, pointer: Option<(f32, f32)>) -> PathBuf {
    let bmp = sheet_bitmap(gpu, mat, bg, dpi, pointer);
    save(gpu, &bmp, name)
}

fn sheet_bitmap(gpu: &Gpu, mat: &mut dyn Material, bg: Option<&ID2D1Bitmap1>, dpi: f32, pointer: Option<(f32, f32)>) -> ID2D1Bitmap1 {
    let k = dpi / 96.0;
    let (w, h) = ((SHEET.0 * k) as u32, (SHEET.1 * k) as u32);
    mat.pointer(pointer);
    // Twice, like the app: the first paint copies the brightness under each shape, the second reads it.
    let mut out = None;
    for pass in 0..2 {
        out = Some(render(gpu, w, h, dpi, |c| {
            if let Some(b) = bg {
                unsafe { c.dc.DrawImage(b, Some(&Vector2 { x: 0.0, y: 0.0 }), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
            }
            for (i, sp) in spots().into_iter().enumerate() {
                c.pal = mat.palette();
                let Some(geom) = c.island_geometry(sp.body, sp.radius, sp.notch, if sp.notch { 10.0 } else { 0.0 }, Edge::Top) else { continue };
                // Each shape is its own window: same picture, its own (far apart) screen position.
                let x = i as i32 * 100_000;
                let monitor = RECT { left: x, top: 0, right: x + w as i32, bottom: h as i32 };
                let bd = Backdrop { shape: &geom, body: sp.body, monitor, origin: (x, 0), k, time: 1.0 + pass as f64 };
                mat.paint(c, &bd);
                c.clip(&geom, 1.0, |c| content(c, &sp, true));
            }
        }));
    }
    out.expect("rendered")
}

fn settings(surface: Surface) -> Settings {
    let mut s = Settings::default();
    s.appearance.surface = surface;
    s.appearance.shape = Shape::Island;
    s
}

#[test]
#[ignore = "writes PNGs to target/surface-preview; run on demand"]
fn glass_preview() {
    let gpu = gpu();
    let mut files = Vec::new();
    for dpi in [96.0, 192.0] {
        let tag = if dpi > 100.0 { "200" } else { "100" };
        let s = settings(Surface::LiquidGlass);
        for (name, bg) in backdrops(&gpu, dpi) {
            let mut m = glass::make_over(&s, Surface::LiquidGlass, Some(bg.clone()));
            files.push(sheet(&gpu, m.as_mut(), Some(&bg), dpi, &format!("glass-{name}-{tag}.png"), None));
            if name == "photo" && dpi < 100.0 {
                // Pointer at the bottom right: the light leans that way.
                let mut m = glass::make_over(&s, Surface::LiquidGlass, Some(bg.clone()));
                files.push(sheet(&gpu, m.as_mut(), Some(&bg), dpi, "glass-photo-pointer-100.png", Some((740.0, 460.0))));
                let mut a = glass::make_over(&settings(Surface::Acrylic), Surface::Acrylic, Some(bg.clone()));
                files.push(sheet(&gpu, a.as_mut(), Some(&bg), dpi, "acrylic-photo-100.png", None));
            }
            if name == "dark" {
                // No capture: the static look.
                let mut m = glass::make_over(&s, Surface::LiquidGlass, None);
                files.push(sheet(&gpu, m.as_mut(), Some(&bg), dpi, &format!("glass-static-{tag}.png"), None));
            }
        }
    }
    // Close-ups at 300 %: the card's top-left corner and the floating pill.
    for (name, bg) in backdrops(&gpu, 288.0) {
        if name != "photo" && name != "wallpaper" {
            continue;
        }
        let s = settings(Surface::LiquidGlass);
        let mut m = glass::make_over(&s, Surface::LiquidGlass, Some(bg.clone()));
        let bmp = sheet_bitmap(&gpu, m.as_mut(), Some(&bg), 288.0, None);
        let px = |x: f32| (x * 3.0) as u32;
        files.push(save_crop(&gpu, &bmp, D2D_RECT_U { left: px(330.0), top: px(50.0), right: px(560.0), bottom: px(200.0) }, &format!("zoom-card-{name}.png")));
        files.push(save_crop(&gpu, &bmp, D2D_RECT_U { left: px(460.0), top: 0, right: px(700.0), bottom: px(52.0) }, &format!("zoom-pill-{name}.png")));
    }
    for f in files {
        println!("{}", f.display());
    }
}

#[test]
#[ignore = "writes PNGs to target/surface-preview; run on demand"]
fn black_and_oled_preview() {
    let gpu = gpu();
    for dpi in [96.0, 192.0] {
        let tag = if dpi > 100.0 { "200" } else { "100" };
        for (surface, name) in [(Surface::Black, "black"), (Surface::PureBlack, "oled")] {
            let s = settings(surface);
            let mut m = make(&s);
            let path = sheet(&gpu, m.as_mut(), None, dpi, &format!("{name}-{tag}.png"), None);
            println!("{}", path.display());
        }
    }
}

#[test]
#[ignore = "writes PNGs to target/surface-preview; run on demand"]
fn lens_map_preview() {
    let gpu = gpu();
    let (w, h) = (SHEET.0 as u32, SHEET.1 as u32);
    let mut lens = super::lens::Lens::new(&gpu.dc, gpu.generation).expect("lens");
    let bmp = render(&gpu, w, h, 96.0, |c| {
        let monitor = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        for sp in spots() {
            let Some(geom) = c.island_geometry(sp.body, sp.radius, sp.notch, if sp.notch { 10.0 } else { 0.0 }, Edge::Top) else { continue };
            let bd = Backdrop { shape: &geom, body: sp.body, monitor, origin: (0, 0), k: 1.0, time: 1.0 };
            lens.shape(c, &bd, super::lens::key(&bd));
            if let Some(m) = lens.map() {
                let r = D2D_RECT_F { left: sp.body.x - 4.0, top: sp.body.y - 4.0, right: sp.body.r() + 4.0, bottom: sp.body.b() + 4.0 };
                unsafe { c.dc.DrawImage(&m, Some(&Vector2 { x: r.left, y: r.top }), Some(&r), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
            }
        }
    });
    println!("{}", save(&gpu, &bmp, "lens-map.png").display());
    // The caustic line in white and the inner shade, over mid grey.
    let mut lens = super::lens::Lens::new(&gpu.dc, gpu.generation).expect("lens");
    let bmp = render(&gpu, w, h, 96.0, |c| {
        c.fill_rect(Rect::new(0.0, 0.0, SHEET.0, SHEET.1), Color::rgb(0x808080));
        let monitor = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        for sp in spots() {
            let Some(geom) = c.island_geometry(sp.body, sp.radius, sp.notch, if sp.notch { 10.0 } else { 0.0 }, Edge::Top) else { continue };
            let bd = Backdrop { shape: &geom, body: sp.body, monitor, origin: (0, 0), k: 1.0, time: 1.0 };
            lens.shape(c, &bd, super::lens::key(&bd));
            lens.light(c, &super::lens::Light { angle: -0.75 * std::f32::consts::PI, strength: 0.0 });
            c.clip(&geom, 1.0, |c| {
                // The card shows the inner shade alone, the rest the white line on top of it.
                lens.paint_rim(c);
                if !sp.card {
                    lens.paint_caustic_white(c, 1.0);
                }
            });
        }
    });
    println!("{}", save(&gpu, &bmp, "lens-caustic.png").display());
}

/// Rough GPU cost of Glass: the open card over the photo at 300 % (a 4K-class screen), frames drawn back to
/// back and read back at the end so the GPU work is inside the time. Prints ms per frame.
#[test]
#[ignore = "timing on the local GPU; run on demand"]
fn glass_cost() {
    let gpu = gpu();
    let dpi = 288.0;
    let k = dpi / 96.0;
    let bg = backdrops(&gpu, dpi).into_iter().find(|(n, _)| *n == "photo").expect("photo").1;
    let (w, h) = ((SHEET.0 * k) as u32, (SHEET.1 * k) as u32);
    let sp = &spots()[3];
    // Black is the baseline: target, clear and shape without any backdrop work.
    for (label, fringe, surface) in [("black (baseline)", false, Surface::Black), ("glass, fringe on", true, Surface::LiquidGlass), ("glass, fringe off", false, Surface::LiquidGlass)] {
        let mut s = settings(surface);
        s.appearance.glass_fringe = fringe;
        let mut m = if surface == Surface::Black { make(&s) } else { glass::make_over(&s, surface, Some(bg.clone())) };
        let frames = 120;
        // One target, like a swap chain: Direct2D's effect caches survive between frames.
        let bmp = target(&gpu, w, h, dpi, D2D1_BITMAP_OPTIONS_TARGET);
        let start = std::time::Instant::now();
        for f in 0..frames {
            draw_into(&gpu, &bmp, dpi, |c| {
                let Some(geom) = c.island_geometry(sp.body, sp.radius, false, 0.0, Edge::Top) else { return };
                let monitor = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                // A moving light, so the rim light is not served from the cache either.
                m.pointer(Some((sp.body.x + f as f32, sp.body.y)));
                let bd = Backdrop { shape: &geom, body: sp.body, monitor, origin: (0, 0), k, time: 1.0 + f as f64 / 60.0 };
                m.paint(c, &bd);
            });
        }
        let cpu = target(&gpu, 4, 4, 96.0, D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
        unsafe {
            cpu.CopyFromBitmap(None, &bmp, Some(&D2D_RECT_U { left: 0, top: 0, right: 4, bottom: 4 })).expect("copy");
            let _ = cpu.Map(D2D1_MAP_OPTIONS_READ).expect("map");
            let _ = cpu.Unmap();
        }
        println!("card at 300 %, {label}: {:.2} ms per frame", start.elapsed().as_secs_f64() * 1000.0 / frames as f64);
    }
}

/// Decodes a PNG into a bitmap at its own pixel size (96 DPI).
fn load_png(gpu: &Gpu, path: &Path) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    unsafe {
        let dec = gpu.wic.CreateDecoderFromFilename(&windows::core::HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let conv = gpu.wic.CreateFormatConverter().ok()?;
        conv.Initialize(&dec.GetFrame(0).ok()?, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        gpu.dc.CreateBitmapFromWicBitmap(&conv, None).ok()
    }
}

/// Puts an earlier set of previews next to the current one: copy `target/surface-preview` to
/// `target/surface-preview-before` first, change the look, run `glass_preview`, then this.
#[test]
#[ignore = "reads two preview folders; run on demand"]
fn before_after() {
    let gpu = gpu();
    let before = out_dir().with_file_name("surface-preview-before");
    for name in ["glass-photo-200.png", "glass-page-200.png", "glass-dark-200.png", "glass-wallpaper-200.png", "zoom-card-photo.png", "glass-static-200.png"] {
        let (Some(a), Some(b)) = (load_png(&gpu, &before.join(name)), load_png(&gpu, &out_dir().join(name))) else { continue };
        let (sa, sb) = unsafe { (a.GetSize(), b.GetSize()) };
        let gap = 16.0;
        let (w, h) = (sa.width + gap + sb.width, sa.height.max(sb.height) + 40.0);
        let bmp = render(&gpu, w as u32, h as u32, 96.0, |c| {
            c.fill_rect(Rect::new(0.0, 0.0, w, h), Color::rgb(0x202020));
            for (img, x, label) in [(&a, 0.0, "Before"), (&b, sa.width + gap, "After")] {
                c.text(label, Rect::new(x + 8.0, 6.0, 300.0, 28.0), Font::ui(20.0).semibold(), Color::WHITE);
                unsafe { c.dc.DrawImage(img, Some(&Vector2 { x, y: 40.0 }), None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
            }
        });
        println!("{}", save(&gpu, &bmp, &format!("before-after-{name}")).display());
    }
}
