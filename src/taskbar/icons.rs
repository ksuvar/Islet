//! App icons as GPU bitmaps: the shell's own icon for a path, a shortcut or `shell:AppsFolder\<id>`
//! (`IShellItemImageFactory`, so packaged apps get their real tile icon), at the size we draw them.
//! Loaded on first draw, cached per GPU generation, dropped when the taskbar turns off.

use crate::gfx::Canvas;
use std::collections::HashMap;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::*;
use windows::core::*;

#[derive(Default)]
pub struct Icons {
    generation: u32,
    map: HashMap<String, Option<ID2D1Bitmap1>>,
}

impl Icons {
    /// The bitmap for `source` (None when the shell has no icon for it). `px` = wanted edge in pixels.
    pub fn get(&mut self, c: &Canvas, source: &str, px: u32) -> Option<ID2D1Bitmap1> {
        if self.generation != c.gpu.generation {
            self.map.clear();
            self.generation = c.gpu.generation;
        }
        if source.is_empty() {
            return None;
        }
        self.map.entry(source.to_string()).or_insert_with(|| load(source, px).and_then(|(w, h, px)| c.bitmap_from_bgra(w, h, &px))).clone()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// Makes straight-alpha pixels premultiplied; already premultiplied data (no channel above alpha) is kept.
pub fn premultiply(px: &mut [u8]) {
    let straight = px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if !straight {
        return;
    }
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
}

/// Shell icon of `source` as premultiplied top-down BGRA.
pub fn load(source: &str, px: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(source), None).ok()?;
        let n = px.clamp(16, 256) as i32;
        let hbm = item.GetImage(SIZE { cx: n, cy: n }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let r = bits(hbm);
        let _ = DeleteObject(hbm.into());
        r
    }
}

fn bits(hbm: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbm.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut out = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let n = GetDIBits(dc, hbm, 0, h as u32, Some(out.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if n == 0 {
            return None;
        }
        premultiply(&mut out);
        Some((w as u32, h as u32, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiply_only_straight_alpha() {
        let mut pre = vec![10, 20, 30, 40, 0, 0, 0, 0];
        premultiply(&mut pre);
        assert_eq!(pre, [10, 20, 30, 40, 0, 0, 0, 0]);
        let mut straight = vec![255, 128, 0, 128, 255, 255, 255, 255];
        premultiply(&mut straight);
        assert_eq!(straight, [128, 64, 0, 128, 255, 255, 255, 255]);
    }
}
