//! Start-menu apps (the shell's Apps folder: desktop and Store apps alike), their icons and launching.
//! Slots store a shell target: `shell:AppsFolder\<app id>` or a plain file path.

use crate::event::{Event, Sender};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::*;

pub const APPS: &str = "shell:AppsFolder\\";

fn name_of(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(sigdn).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// Lists the Start-menu apps on a short-lived thread; replies `capture.apps` = [[name, target], ...] sorted.
pub fn list(out: Sender) {
    let spawned = std::thread::Builder::new().name("capture.apps".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut apps: Vec<(String, String)> = Vec::new();
        unsafe {
            let folder: Result<IShellItem> = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None);
            if let Ok(e) = folder.and_then(|f| f.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems)) {
                let mut batch: [Option<IShellItem>; 32] = Default::default();
                loop {
                    let mut n = 0u32;
                    if e.Next(&mut batch, Some(&mut n)).is_err() || n == 0 {
                        break;
                    }
                    for item in batch.iter_mut().take(n as usize).filter_map(Option::take) {
                        if let (Some(name), Some(id)) = (name_of(&item, SIGDN_NORMALDISPLAY), name_of(&item, SIGDN_PARENTRELATIVEPARSING)) {
                            apps.push((name, format!("{APPS}{id}")));
                        }
                    }
                }
            }
            CoUninitialize();
        }
        sort(&mut apps);
        out.send(Event::Custom("capture.apps", apps.into_iter().map(|(n, t)| serde_json::json!([n, t])).collect()));
    });
    if let Err(e) = spawned {
        crate::log_warn!("capture: app list thread not started: {e}");
    }
}

/// Alphabetical (case-insensitive), without empty names or duplicate targets.
fn sort(apps: &mut Vec<(String, String)>) {
    apps.retain(|a| !a.0.trim().is_empty());
    apps.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.1.cmp(&b.1)));
    apps.dedup_by(|a, b| a.1 == b.1);
}

/// Opens a slot target (Apps-folder id, file, folder or URL).
pub fn launch(target: &str) {
    if target.is_empty() {
        return;
    }
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        crate::log_warn!("capture: could not open {target} ({})", r.0 as isize);
    }
}

/// Display name of a slot target.
pub fn display_name(target: &str) -> Option<String> {
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(target), None) }.ok()?;
    name_of(&item, SIGDN_NORMALDISPLAY)
}

/// The target's icon at `px` x `px` as premultiplied BGRA (top-down). UI thread (STA) is fine.
pub fn icon(target: &str, px: i32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
        let hbm = f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY).ok()?;
        let out = dib_pixels(hbm);
        let _ = DeleteObject(hbm.into());
        out
    }
}

fn dib_pixels(hbm: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbm.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth.max(1) as u32, bm.bmHeight.unsigned_abs().max(1));
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let n = GetDIBits(dc, hbm, 0, h, Some(px.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if n == 0 {
            return None;
        }
        fix_alpha(&mut px);
        Some((w, h, px))
    }
}

/// Shell bitmaps are premultiplied when they carry alpha; icons without any alpha are opaque.
fn fix_alpha(px: &mut [u8]) {
    if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    } else {
        // Keep it valid premultiplied data whatever the source did.
        px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| {
            let a = p[3];
            p[0] = p[0].min(a);
            p[1] = p[1].min(a);
            p[2] = p[2].min(a);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_without_duplicates_or_blanks() {
        let mut v = vec![
            ("paint".to_string(), "b".to_string()),
            ("Calculator".to_string(), "a".to_string()),
            (" ".to_string(), "x".to_string()),
            ("Paint".to_string(), "b".to_string()),
        ];
        sort(&mut v);
        assert_eq!(v.iter().map(|a| a.1.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn alpha_is_made_valid() {
        let mut opaque = vec![10, 20, 30, 0, 1, 2, 3, 0];
        fix_alpha(&mut opaque);
        assert_eq!(opaque, [10, 20, 30, 255, 1, 2, 3, 255]);
        let mut pm = vec![200, 100, 50, 128];
        fix_alpha(&mut pm);
        assert_eq!(pm, [128, 100, 50, 128]);
    }
}
