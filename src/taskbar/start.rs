//! Islet's Start menu: search box, pinned apps grid, "All apps" (the shell's Applications folder, the same
//! list Windows' Start uses), power menu. Opens above the Start button, takes the keyboard while open (typing
//! searches, arrows pick, Enter opens, Esc closes) and closes when it loses focus. Built on open, dropped on
//! close (the app list is read fresh each time: no watcher while closed).

use super::apps;
use super::icons::Icons;
use crate::gfx::controls::{Pointer, PointerKind, TextInput};
use crate::gfx::draw::Edge;
use crate::gfx::material::Palette;
use crate::gfx::{Canvas, Color, Font, Gpu, Rect};
use crate::i18n::t;
use crate::window::{Input, Opts, Window};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

pub const OWNER: &str = "taskbar.start";
const W: f32 = 560.0;
const H: f32 = 620.0;
const PAD: f32 = 20.0;
const COLS: usize = 6;
const TILE: (f32, f32) = ((W - 2.0 * PAD) / COLS as f32, 82.0);
const ROW: f32 = 38.0;

/// An entry of the shell's Applications folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    /// Parsing name inside `shell:AppsFolder` (an AppUserModelID or a known-folder path).
    pub id: String,
}

pub enum Act {
    Launch(String),
    TogglePin(String),
    Close,
}

/// Every app in the shell's Applications folder, sorted by name.
pub fn all_apps() -> Vec<Entry> {
    let mut v = Vec::new();
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KNOWN_FOLDER_FLAG(0), None) else { return v };
        let Ok(en) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return v };
        loop {
            let mut item = [None];
            let mut n = 0u32;
            if en.Next(&mut item, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(it) = item[0].take() else { break };
            let s = |sig| {
                it.GetDisplayName(sig).ok().map(|p| {
                    let r = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as _));
                    r
                })
            };
            if let (Some(name), Some(id)) = (s(SIGDN_NORMALDISPLAY), s(SIGDN_PARENTRELATIVEPARSING)) {
                v.push(Entry { name, id });
            }
        }
    }
    v.sort_by_key(|e| e.name.to_lowercase());
    v.dedup_by(|a, b| a.id == b.id);
    v
}

/// Entries whose name contains every word of `q` (case-insensitive); names starting with `q` first.
pub fn search<'a>(all: &'a [Entry], q: &str) -> Vec<&'a Entry> {
    let q = q.trim().to_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<&Entry> = all.iter().filter(|e| {
        let n = e.name.to_lowercase();
        words.iter().all(|w| n.contains(w))
    }).collect();
    hits.sort_by_key(|e| !e.name.to_lowercase().starts_with(&q));
    hits
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    Pin(usize),
    Row(usize),
    Power,
}

pub struct StartMenu {
    win: Window,
    pal: Palette,
    k: f32,
    search: TextInput,
    pins: Vec<apps::Pin>,
    all: Vec<Entry>,
    scroll: f32,
    hover: Option<Spot>,
    /// Keyboard selection in the visible list.
    sel: usize,
    spots: Vec<(Rect, Spot)>,
    /// A menu we opened took the focus for a moment: do not close on that.
    menu_until: Option<Instant>,
}

impl StartMenu {
    pub fn open(gpu: &Gpu, pal: Palette, anchor: RECT, mon: RECT, edge: Edge, pins: &[apps::Pin]) -> Result<StartMenu> {
        let mut win = Window::new(gpu, Opts { owner: OWNER, topmost: true, click_through: false, parent: None })?;
        let k = {
            let (mut dx, mut dy) = (96u32, 96u32);
            unsafe {
                let m = windows::Win32::Graphics::Gdi::MonitorFromRect(&anchor, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST);
                let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(m, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            }
            dx.max(96) as f32 / 96.0
        };
        let r = super::preview::place(anchor, mon, edge, (W * k) as i32, (H * k) as i32, (8.0 * k) as i32);
        win.place(r)?;
        unsafe {
            let _ = SetWindowPos(win.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            // We were just clicked, so Windows lets us take the keyboard for the search box.
            let _ = SetForegroundWindow(win.hwnd);
            let _ = SetFocus(Some(win.hwnd));
        }
        let mut search = TextInput::new(t("start.search"), "");
        search.placeholder = t("start.search").into();
        search.focused = true;
        Ok(StartMenu { win, pal, k, search, pins: pins.to_vec(), all: all_apps(), scroll: 0.0, hover: None, sel: 0, spots: Vec::new(), menu_until: None })
    }

    pub fn visible(&self) -> bool {
        true
    }

    fn results(&self) -> Vec<Entry> {
        if self.search.text.trim().is_empty() {
            self.all.clone()
        } else {
            search(&self.all, &self.search.text).into_iter().cloned().collect()
        }
    }

    fn searching(&self) -> bool {
        !self.search.text.trim().is_empty()
    }

    pub fn draw(&mut self, gpu: &Gpu, icons: &mut Icons) -> Result<()> {
        let pal = self.pal;
        let k = self.k;
        let searching = self.searching();
        let results = self.results();
        let pins = &self.pins;
        let (hover, sel, scroll) = (self.hover, self.sel, self.scroll);
        let search = &mut self.search;
        let mut spots = Vec::new();
        self.win.draw(gpu, pal, |c| {
            let all = Rect::new(0.0, 0.0, W, H);
            let bg = if pal.light { Color::rgb(0xf3f3f3).alpha(0.98) } else { Color::rgb(0x1f1f1f).alpha(0.98) };
            c.fill_rrect(all.inset(0.5, 0.5), 8.0, bg);
            c.stroke_rrect(all.inset(0.5, 0.5), 8.0, pal.hairline, 1.0);
            search.draw(c, Rect::new(PAD, PAD, W - 2.0 * PAD, 36.0), 1.0);
            let mut y = PAD + 36.0 + 18.0;
            let px = (32.0 * k).ceil() as u32;
            if !searching && !pins.is_empty() {
                c.text(t("start.pinned"), Rect::new(PAD + 8.0, y, 200.0, 20.0), Font::ui(13.0).semibold(), pal.fg);
                y += 28.0;
                for (i, p) in pins.iter().take(COLS * 2).enumerate() {
                    let r = Rect::new(PAD + (i % COLS) as f32 * TILE.0, y + (i / COLS) as f32 * TILE.1, TILE.0, TILE.1);
                    if hover == Some(Spot::Pin(i)) {
                        c.fill_rrect(r.inset(2.0, 2.0), 6.0, pal.control);
                    }
                    icon(c, icons, &p.icon, &p.name, Rect::new(r.cx() - 16.0, r.y + 10.0, 32.0, 32.0), px);
                    c.text(&p.name, Rect::new(r.x + 4.0, r.y + 48.0, r.w - 8.0, 28.0), Font::ui(11.0).center(), pal.fg);
                    spots.push((r, Spot::Pin(i)));
                }
                y += TILE.1 * pins.len().min(COLS * 2).div_ceil(COLS) as f32 + 10.0;
            }
            let title = if searching { t("start.open") } else { t("start.all") };
            c.text(title, Rect::new(PAD + 8.0, y, 200.0, 20.0), Font::ui(13.0).semibold(), pal.fg);
            y += 28.0;
            let list = Rect::new(PAD, y, W - 2.0 * PAD, H - 56.0 - y);
            if results.is_empty() {
                c.text(t("start.none"), Rect::new(list.x + 8.0, list.y, list.w, ROW), Font::ui(12.0), pal.fg2);
            }
            if let Some(clip) = c.island_geometry(list, 0.0, false, 0.0, Edge::Top) {
                let rows: Vec<(usize, Rect)> = results
                    .iter()
                    .enumerate()
                    .map(|(i, _)| (i, Rect::new(list.x, list.y + i as f32 * ROW - scroll, list.w, ROW)))
                    .filter(|(_, r)| r.b() > list.y && r.y < list.b())
                    .collect();
                c.clip(&clip, 1.0, |c| {
                    for &(i, r) in &rows {
                        let e = &results[i];
                        if hover == Some(Spot::Row(i)) || (searching && i == sel) {
                            c.fill_rrect(r.inset(0.0, 1.0), 4.0, pal.control);
                        }
                        icon(c, icons, &format!("shell:AppsFolder\\{}", e.id), &e.name, Rect::new(r.x + 10.0, r.cy() - 12.0, 24.0, 24.0), px);
                        c.text(&e.name, Rect::new(r.x + 46.0, r.y, r.w - 52.0, r.h), Font::ui(12.5), pal.fg);
                    }
                });
                for (i, r) in rows {
                    let vis = Rect::new(r.x, r.y.max(list.y), r.w, r.b().min(list.b()) - r.y.max(list.y));
                    spots.push((vis, Spot::Row(i)));
                }
            }
            // Footer with the power button.
            c.fill_rect(Rect::new(0.0, H - 56.0, W, 1.0), pal.hairline);
            let pw = Rect::new(W - PAD - 40.0, H - 48.0, 40.0, 40.0);
            if hover == Some(Spot::Power) {
                c.fill_rrect(pw, 6.0, pal.control);
            }
            c.icon('\u{E7E8}', pw, 16.0, pal.fg);
            spots.push((pw, Spot::Power));
        })?;
        self.spots = spots;
        Ok(())
    }

    fn at(&self, x: i32, y: i32) -> (f32, f32, Option<Spot>) {
        let (x, y) = (x as f32 / self.k, y as f32 / self.k);
        (x, y, self.spots.iter().find(|(r, _)| r.contains(x, y)).map(|s| s.1))
    }

    fn activate(&mut self, s: Spot) -> Option<Act> {
        match s {
            Spot::Pin(i) => self.pins.get(i).map(|p| Act::Launch(p.raw.clone())),
            Spot::Row(i) => self.results().get(i).map(|e| Act::Launch(e.id.clone())),
            Spot::Power => {
                self.power_menu();
                None
            }
        }
    }

    fn menu(&mut self, items: &[(u32, &str)]) -> u32 {
        let r = crate::shell::popup_menu(self.win.hwnd, items);
        self.menu_until = Some(Instant::now() + Duration::from_millis(400));
        unsafe {
            let _ = SetForegroundWindow(self.win.hwnd);
        }
        r
    }

    fn power_menu(&mut self) {
        let items = [(1, t("start.lock")), (2, t("start.sleep")), (3, t("start.sign_out")), (0, ""), (4, t("start.restart")), (5, t("start.shut_down"))];
        match self.menu(&items) {
            1 => power(Power::Lock),
            2 => power(Power::Sleep),
            3 => power(Power::SignOut),
            4 => power(Power::Restart),
            5 => power(Power::ShutDown),
            _ => {}
        }
    }

    /// Input on the menu window. Returns (redraw, action).
    pub fn input(&mut self, input: Input) -> (bool, Option<Act>) {
        match input {
            Input::Move(x, y) => {
                let (_, _, s) = self.at(x, y);
                (std::mem::replace(&mut self.hover, s) != s, None)
            }
            Input::Leave => (self.hover.take().is_some(), None),
            Input::Down(x, y) => {
                let (lx, ly, _) = self.at(x, y);
                let c = self.search.pointer(Pointer { x: lx, y: ly, kind: PointerKind::Down });
                self.search.focused = true;
                (c.redraw(), None)
            }
            Input::Up(x, y) => match self.at(x, y).2 {
                Some(s) => (false, self.activate(s)),
                None => (false, None),
            },
            Input::RUp(x, y) => {
                let id = match self.at(x, y).2 {
                    Some(Spot::Pin(i)) => self.pins.get(i).map(|p| p.raw.clone()),
                    Some(Spot::Row(i)) => self.results().get(i).map(|e| e.id.clone()),
                    _ => None,
                };
                let Some(id) = id else { return (false, None) };
                let pinned = self.pins.iter().any(|p| p.raw == id);
                match self.menu(&[(1, t("start.open")), (2, t(if pinned { "tb.unpin" } else { "tb.pin" }))]) {
                    1 => (false, Some(Act::Launch(id))),
                    2 => {
                        if pinned {
                            self.pins.retain(|p| p.raw != id);
                        } else {
                            self.pins.push(apps::Pin::resolve(&id));
                        }
                        (true, Some(Act::TogglePin(id)))
                    }
                    _ => (false, None),
                }
            }
            Input::Wheel(d) => {
                let n = self.results().len() as f32;
                let max = (n * ROW - 200.0).max(0.0);
                self.scroll = (self.scroll - d as f32 / 120.0 * ROW * 3.0).clamp(0.0, max);
                (true, None)
            }
            Input::Key(k) if k.ch == '\0' && k.vk == VK_ESCAPE.0 => (false, Some(Act::Close)),
            Input::Key(k) if k.ch == '\0' && (k.vk == VK_DOWN.0 || k.vk == VK_UP.0) => {
                let n = self.results().len();
                if n > 0 {
                    self.sel = if k.vk == VK_DOWN.0 { (self.sel + 1).min(n - 1) } else { self.sel.saturating_sub(1) };
                    let top = self.sel as f32 * ROW;
                    if top < self.scroll {
                        self.scroll = top;
                    } else if top + ROW > self.scroll + 300.0 {
                        self.scroll = top + ROW - 300.0;
                    }
                }
                (true, None)
            }
            Input::Key(k) if k.ch == '\0' && k.vk == VK_RETURN.0 => {
                let first = if self.searching() { self.results().get(self.sel).map(|e| e.id.clone()) } else { None };
                (false, first.map(Act::Launch))
            }
            Input::Key(k) => {
                let c = self.search.key(k);
                if matches!(c, crate::gfx::controls::Change::Value(_)) {
                    self.sel = 0;
                    self.scroll = 0.0;
                }
                (c.redraw(), None)
            }
            Input::Focus(false) if self.menu_until.is_none_or(|t| Instant::now() > t) => (false, Some(Act::Close)),
            _ => (false, None),
        }
    }
}

fn icon(c: &mut Canvas, icons: &mut Icons, source: &str, name: &str, r: Rect, px: u32) {
    match icons.get(c, source, px) {
        Some(b) => c.image(&b, r, 0.0, 1.0),
        None => {
            c.fill_rrect(r, 6.0, c.pal.control);
            let ch: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            c.text(&ch, r, Font::ui(r.h * 0.5).semibold().center(), c.pal.fg);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Power {
    Lock,
    Sleep,
    SignOut,
    Restart,
    ShutDown,
}

fn power(p: Power) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let shutdown = |args: &[&str]| {
        let exe = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("System32\\shutdown.exe");
        if let Err(e) = std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).spawn() {
            crate::log_warn!("start: {p:?} failed: {e}");
        }
    };
    crate::log_info!("start: power {p:?}");
    unsafe {
        match p {
            Power::Lock => {
                let _ = windows::Win32::System::Shutdown::LockWorkStation();
            }
            Power::Sleep => {
                windows::Win32::System::Power::SetSuspendState(0, 0, 0);
            }
            Power::SignOut => shutdown(&["/l"]),
            Power::Restart => shutdown(&["/r", "/t", "0"]),
            Power::ShutDown => shutdown(&["/s", "/hybrid", "/t", "0"]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str) -> Entry {
        Entry { name: name.into(), id: name.into() }
    }

    #[test]
    fn search_matches_words_prefix_first() {
        let all = vec![e("Calculator"), e("Windows Media Player"), e("Paint"), e("Media Creator")];
        let names = |q| search(&all, q).iter().map(|e| e.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names("calc"), ["Calculator"]);
        assert_eq!(names("media"), ["Media Creator", "Windows Media Player"]);
        assert_eq!(names("PLAYER win"), ["Windows Media Player"]);
        assert!(names("zzz").is_empty());
    }
}
