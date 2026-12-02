//! One taskbar window per display: an inverted notch hanging from the screen edge (concave outer corners)
//! or a floating pill, along the bottom / left / right. Content along the main axis: Start, pinned + running
//! apps (dock magnification, launch bounce, running dot / focused line), divider, now playing (art +
//! play/pause), Wi-Fi, volume, tray overflow, clock + date, notification bell.
//!
//! The window is sized to the shape (never a screen-wide transparent click-eater); it grows to make room for
//! magnified icons only while the pointer is over it or icons still move. Hidden states: `Gone` (a fullscreen
//! app in front) and `Strip` (a maximized window in front, or auto-hide on the side): a 2 px line on the edge
//! that brings the bar back when the pointer touches it.

use super::apps::{App, Win};
use super::dock::{self, Dock};
use super::icons::Icons;
use super::status::Status;
use crate::event::MediaState;
use crate::gfx::draw::Edge;
use crate::gfx::material::{self, Backdrop, Material};
use crate::gfx::{Canvas, Color, Font, Gpu, Rect};
use crate::settings::{Settings, TaskbarPosition, TaskbarStyle};
use crate::window::{Opts, Window};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WM_APP};
use windows::core::Result;

pub const OWNER: &str = "taskbar.bar";
/// AppBar notifications: `Input::App(WM_APPBAR, ABN_*, lparam)`.
pub const WM_APPBAR: u32 = WM_APP + 0x41;

/// Base sizes in DIPs at 100 %.
const THICK: f32 = 52.0;
const CELL: f32 = 48.0;
const ICON: f32 = 30.0;
const EAR: f32 = 12.0;
const PAD: f32 = 10.0;

/// What a spot on the bar does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Pad,
    Divider,
    Start,
    App(usize),
    Art,
    PlayPause,
    Net,
    Volume,
    Tray,
    Clock,
    Bell,
}

impl Hit {
    fn clickable(self) -> bool {
        !matches!(self, Hit::Pad | Hit::Divider)
    }
}

/// Maps the bar's own axes (main = along the edge, cross = distance from the edge) to monitor-local DIPs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub edge: Edge,
    /// Monitor size in DIPs.
    pub mon: (f32, f32),
}

impl Geo {
    pub fn horizontal(&self) -> bool {
        matches!(self.edge, Edge::Bottom | Edge::Top)
    }

    pub fn main_len(&self) -> f32 {
        if self.horizontal() { self.mon.0 } else { self.mon.1 }
    }

    /// Main-axis span `u..u+du`, `v..v+dv` away from the edge.
    pub fn rect(&self, u: f32, du: f32, v: f32, dv: f32) -> Rect {
        match self.edge {
            Edge::Bottom => Rect::new(u, self.mon.1 - v - dv, du, dv),
            Edge::Top => Rect::new(u, v, du, dv),
            Edge::Left => Rect::new(v, u, dv, du),
            Edge::Right => Rect::new(self.mon.0 - v - dv, u, dv, du),
        }
    }

    pub fn main_of(&self, x: f32, y: f32) -> f32 {
        if self.horizontal() { x } else { y }
    }
}

/// Lays segments end to end, centred on the main axis. Returns (start, [(hit, u, len)]).
pub fn layout(main_len: f32, segs: &[(Hit, f32)]) -> (f32, Vec<(Hit, f32, f32)>) {
    let total: f32 = segs.iter().map(|s| s.1).sum();
    let u0 = ((main_len - total) / 2.0).max(0.0);
    let mut u = u0;
    let out = segs
        .iter()
        .map(|&(h, len)| {
            let r = (h, u, len);
            u += len;
            r
        })
        .collect();
    (u0, out)
}

/// Visibility of one bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Shown,
    /// 2 px line on the edge; touching it reveals the bar.
    Strip,
    /// Fullscreen app in front: nothing at all.
    Gone,
}

/// Everything the bars draw, shared by all of them.
pub struct Model<'a> {
    pub wins: &'a [Win],
    pub fg: isize,
    pub status: &'a Status,
    pub media: Option<&'a MediaState>,
    /// (app key, seconds since launch) of bouncing icons.
    pub bounces: &'a [(String, f32)],
    pub settings: &'a Settings,
}

pub struct Bar {
    pub win: Window,
    pub monitor: isize,
    /// Monitor rect, screen px.
    pub mon: RECT,
    /// px per DIP.
    pub k: f32,
    pub geo: Geo,
    /// The apps shown here (all, or this display's with per-screen apps).
    pub apps: Vec<App>,
    pub dock: Dock,
    material: Box<dyn Material>,
    /// Clickable spots, monitor-local DIPs, from the last layout.
    pub hits: Vec<(Rect, Hit)>,
    /// Pointer in monitor-local DIPs while over the window.
    pub pointer: Option<(f32, f32)>,
    pub shown: Shown,
    /// The window currently covers the magnification headroom.
    expanded: bool,
    appbar: bool,
    /// Window rect (screen px) last placed.
    rect: RECT,
    /// Monitor-local DIP of the window's top-left.
    origin: (f32, f32),
    art: Option<(u64, u32, ID2D1Bitmap1)>,
}

fn monitor_info(h: isize) -> (RECT, f32) {
    let m = HMONITOR(h as _);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dx, mut dy) = (96u32, 96u32);
    unsafe {
        let _ = GetMonitorInfoW(m, &mut mi);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    }
    (mi.rcMonitor, dx.max(96) as f32 / 96.0)
}

pub fn edge_of(p: TaskbarPosition) -> Edge {
    match p {
        TaskbarPosition::Bottom => Edge::Bottom,
        TaskbarPosition::Left => Edge::Left,
        TaskbarPosition::Right => Edge::Right,
    }
}

/// Sizes scaled by appearance.size.
pub struct Metrics {
    pub thick: f32,
    pub cell: f32,
    pub icon: f32,
    pub gap: f32,
    pub max: f32,
}

pub fn metrics(s: &Settings) -> Metrics {
    let k = (s.appearance.size / 100.0).clamp(0.6, 1.6);
    let max = if s.taskbar.dock_effect { (s.taskbar.dock_size / 100.0).clamp(1.0, 2.0) } else { 1.0 };
    let gap = if s.taskbar.style == TaskbarStyle::Island { 6.0 } else { 0.0 };
    Metrics { thick: THICK * k, cell: CELL * k, icon: ICON * k, gap, max }
}

impl Bar {
    pub fn new(gpu: &Gpu, monitor: isize, s: &Settings) -> Result<Self> {
        let win = Window::new(gpu, Opts { owner: OWNER, topmost: true, click_through: false, parent: None })?;
        let (mon, k) = monitor_info(monitor);
        let geo = Geo { edge: edge_of(s.taskbar.position), mon: ((mon.right - mon.left) as f32 / k, (mon.bottom - mon.top) as f32 / k) };
        let material = material::make(s);
        if material.exclude_from_capture() {
            // A live backdrop must not see this window (it would blur its own last frame and wake the island).
            use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
            unsafe {
                let _ = SetWindowDisplayAffinity(win.hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
        }
        Ok(Bar {
            win,
            monitor,
            mon,
            k,
            geo,
            apps: Vec::new(),
            dock: Dock::default(),
            material,
            hits: Vec::new(),
            pointer: None,
            shown: Shown::Shown,
            expanded: false,
            appbar: false,
            rect: RECT::default(),
            origin: (0.0, 0.0),
            art: None,
        })
    }

    /// Stops the live backdrop while a game is in front (anti-cheat rules).
    pub fn set_paused(&mut self, paused: bool) {
        self.material.set_paused(paused);
    }

    pub fn rebuild(&mut self, gpu: &Gpu) -> Result<()> {
        self.art = None;
        self.win.surface.rebuild(gpu)
    }

    fn appbar_data(&self) -> APPBARDATA {
        APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.win.hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() }
    }

    /// Reserves the bar's band on the edge (so maximized windows stop above it), or gives it back.
    pub fn reserve(&mut self, on: bool, m: &Metrics) {
        let mut d = self.appbar_data();
        if !on {
            if self.appbar {
                unsafe { SHAppBarMessage(ABM_REMOVE, &mut d) };
                self.appbar = false;
            }
            return;
        }
        if !self.appbar {
            unsafe { SHAppBarMessage(ABM_NEW, &mut d) };
            self.appbar = true;
        }
        let band = ((m.thick + m.gap) * self.k).round() as i32;
        let r = self.mon;
        let (edge, rc) = match self.geo.edge {
            Edge::Bottom | Edge::Top => (ABE_BOTTOM, RECT { top: r.bottom - band, ..r }),
            Edge::Left => (ABE_LEFT, RECT { right: r.left + band, ..r }),
            Edge::Right => (ABE_RIGHT, RECT { left: r.right - band, ..r }),
        };
        d.uEdge = edge;
        d.rc = rc;
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            match self.geo.edge {
                Edge::Bottom | Edge::Top => d.rc.top = d.rc.bottom - band,
                Edge::Left => d.rc.right = d.rc.left + band,
                Edge::Right => d.rc.left = d.rc.right - band,
            }
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
    }

    /// Segments along the main axis for the current state.
    fn segments(&self, c: &Canvas, m: &Metrics, model: &Model) -> Vec<(Hit, f32)> {
        let mut v = vec![(Hit::Pad, PAD), (Hit::Start, m.cell)];
        v.extend(self.dock.sizes(self.apps.len(), m.cell).enumerate().map(|(i, len)| (Hit::App(i), len)));
        v.push((Hit::Divider, 13.0));
        if model.media.is_some() {
            v.push((Hit::Art, m.cell * 0.8));
            v.push((Hit::PlayPause, m.cell * 0.66));
        }
        v.push((Hit::Net, m.cell * 0.72));
        v.push((Hit::Volume, m.cell * 0.72));
        v.push((Hit::Tray, m.cell * 0.6));
        let clock = if self.geo.horizontal() {
            let f = Font::ui(12.5).semibold();
            c.measure(&model.status.time, f).0.max(c.measure(&model.status.date, Font::ui(11.5)).0) + 20.0
        } else {
            m.cell
        };
        v.push((Hit::Clock, clock));
        v.push((Hit::Bell, m.cell * 0.72));
        v.push((Hit::Pad, PAD));
        v
    }

    /// Unmagnified app centres on the main axis (magnification targets do not move with the effect).
    fn base_centers(&self, c: &Canvas, m: &Metrics, model: &Model) -> Vec<f32> {
        let segs: Vec<(Hit, f32)> = self.segments(c, m, model).into_iter().map(|(h, l)| if let Hit::App(_) = h { (h, m.cell) } else { (h, l) }).collect();
        let (_, l) = layout(self.geo.main_len(), &segs);
        l.iter().filter(|s| matches!(s.0, Hit::App(_))).map(|s| s.1 + s.2 / 2.0).collect()
    }

    /// Re-aims magnification at the pointer.
    pub fn aim(&mut self, gpu: &Gpu, m: &Metrics, model: &Model) {
        let c = Canvas::new(gpu, self.material.palette(), 0.0);
        let centers = self.base_centers(&c, m, model);
        let p = self.pointer.filter(|_| m.max > 1.0 && self.shown == Shown::Shown).map(|(x, y)| self.geo.main_of(x, y));
        self.dock.aim(&centers, p, m.cell, m.max);
    }

    /// Places the window for the current state and draws it.
    pub fn render(&mut self, gpu: &Gpu, icons: &mut Icons, m: &Metrics, model: &Model, animating: bool) -> Result<()> {
        if self.shown == Shown::Gone {
            self.win.hide();
            self.rect = RECT::default();
            return Ok(());
        }
        let pal = self.material.palette();
        let segs = {
            let c = Canvas::new(gpu, pal, 0.0);
            self.segments(&c, m, model)
        };
        let (u0, lay) = layout(self.geo.main_len(), &segs);
        let total: f32 = segs.iter().map(|s| s.1).sum();
        let geo = self.geo;
        // Window extent (monitor-local DIPs).
        let strip = self.shown == Shown::Strip;
        let expanded = !strip && (self.pointer.is_some() || animating);
        let extra = if expanded { dock::max_extra(m.cell, m.max).max(m.cell) } else { 0.0 };
        let head = if expanded { m.icon * (m.max - 1.0).max(0.45) + m.icon * 0.5 } else { 0.0 };
        let wr = if strip {
            geo.rect(u0, total, 0.0, 2.0 / self.k)
        } else {
            let span = total + 2.0 * EAR + extra;
            geo.rect((geo.main_len() - span) / 2.0, span, 0.0, m.gap + m.thick + head)
        };
        let px = RECT {
            left: self.mon.left + (wr.x * self.k).floor() as i32,
            top: self.mon.top + (wr.y * self.k).floor() as i32,
            right: self.mon.left + (wr.r() * self.k).ceil() as i32,
            bottom: self.mon.top + (wr.b() * self.k).ceil() as i32,
        };
        if px != self.rect {
            self.win.place(px)?;
            if self.rect == RECT::default() {
                unsafe {
                    let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            self.rect = px;
        }
        self.expanded = expanded;
        self.origin = ((px.left - self.mon.left) as f32 / self.k, (px.top - self.mon.top) as f32 / self.k);
        self.hits = lay.iter().filter(|s| s.0.clickable()).map(|&(h, u, l)| (geo.rect(u, l, m.gap, m.thick), h)).collect();
        if strip {
            let line = geo.rect(u0 + total * 0.3, total * 0.4, 0.0, 2.0 / self.k);
            let o = self.origin;
            return self.win.draw(gpu, pal, |c| {
                c.set_transform(1.0, -o.0, -o.1);
                c.fill_rect(line, pal.fg3.alpha(0.5));
            });
        }
        let body = geo.rect(u0, total, m.gap, m.thick);
        let notch = model.settings.taskbar.style == TaskbarStyle::Notch;
        let radius = if notch { 18.0 } else { (m.thick / 2.0).min(20.0) } * (model.settings.appearance.corners / 100.0).clamp(0.2, 1.0);
        let (o, mon, k) = (self.origin, self.mon, self.k);
        let hover = self.pointer.and_then(|(x, y)| self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1));
        let apps = &self.apps;
        let dock = &self.dock;
        let material = &mut self.material;
        let art = &mut self.art;
        self.win.draw(gpu, pal, |c| {
            c.set_transform(1.0, -o.0, -o.1);
            let Some(g) = c.island_geometry(body, radius, notch, if notch { EAR } else { 0.0 }, geo.edge) else { return };
            // Our transform makes drawing space monitor-local DIPs, so DIP (0, 0) is the monitor's corner.
            material.paint(c, &Backdrop { shape: &g, body, monitor: mon, origin: (mon.left, mon.top), k, time: c.time });
            let p = c.pal;
            for &(h, u, len) in &lay {
                let cell = geo.rect(u, len, m.gap, m.thick);
                if hover == Some(h) && !matches!(h, Hit::App(_)) {
                    c.fill_rrect(cell.inset(3.0, 6.0), 6.0, p.control);
                }
                match h {
                    Hit::Start => draw_start(c, cell.center_square(m.icon * 0.72), p.fg),
                    Hit::App(i) => draw_app(c, icons, k, m, geo, &apps[i], dock.scale(i), u, len, model, hover == Some(h)),
                    Hit::Divider => {
                        let d = geo.rect(u + len / 2.0 - 0.5, 1.0, m.gap + m.thick * 0.28, m.thick * 0.44);
                        c.fill_rect(d, p.hairline);
                    }
                    Hit::Art => {
                        if let Some(ms) = model.media {
                            draw_art(c, art, ms, cell.center_square(m.icon * 0.95));
                        }
                    }
                    Hit::PlayPause => {
                        let playing = model.media.is_some_and(|ms| ms.playing);
                        c.icon(if playing { '\u{E769}' } else { '\u{E768}' }, cell, 15.0, p.fg);
                    }
                    Hit::Net => c.icon(model.status.net.glyph(), cell, 15.0, if model.status.net == super::status::Net::None { p.fg3 } else { p.fg }),
                    Hit::Volume => {
                        let (l, mu) = model.status.volume.unwrap_or((1.0, false));
                        c.icon(crate::huds::volume::glyph(l, mu), cell, 15.0, p.fg);
                    }
                    Hit::Tray => {
                        let g = match geo.edge {
                            Edge::Bottom | Edge::Top => '\u{E70E}',
                            Edge::Left => '\u{E76C}',
                            Edge::Right => '\u{E76B}',
                        };
                        c.icon(g, cell, 12.0, p.fg2);
                    }
                    Hit::Clock => {
                        if geo.horizontal() {
                            let (t, d) = (cell.inset(0.0, cell.h * 0.18), Font::ui(11.5).center());
                            c.text(&model.status.time, Rect::new(t.x, t.y, t.w, t.h / 2.0), Font::ui(12.5).semibold().center(), p.fg);
                            c.text(&model.status.date, Rect::new(t.x, t.cy(), t.w, t.h / 2.0), d, p.fg2);
                        } else {
                            c.text(&model.status.time, cell, Font::ui(11.0).semibold().center(), p.fg);
                        }
                    }
                    Hit::Bell => c.icon('\u{EA8F}', cell, 15.0, p.fg),
                    Hit::Pad => {}
                }
            }
        })
    }

    /// Client px -> monitor-local DIPs.
    pub fn local(&self, x: i32, y: i32) -> (f32, f32) {
        (self.origin.0 + x as f32 / self.k, self.origin.1 + y as f32 / self.k)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    /// Screen px rect of a hit (anchor for previews and the Start menu).
    pub fn screen_rect(&self, h: Hit) -> Option<RECT> {
        let r = self.hits.iter().find(|x| x.1 == h)?.0;
        Some(RECT {
            left: self.mon.left + (r.x * self.k) as i32,
            top: self.mon.top + (r.y * self.k) as i32,
            right: self.mon.left + (r.r() * self.k) as i32,
            bottom: self.mon.top + (r.b() * self.k) as i32,
        })
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        if self.appbar {
            let mut d = self.appbar_data();
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut d) };
        }
    }
}

/// Our Start glyph: four rounded tiles.
fn draw_start(c: &Canvas, r: Rect, col: Color) {
    let g = r.w * 0.1;
    let s = (r.w - g) / 2.0;
    for (dx, dy) in [(0.0, 0.0), (s + g, 0.0), (0.0, s + g), (s + g, s + g)] {
        c.fill_rrect(Rect::new(r.x + dx, r.y + dy, s, s), s * 0.22, col);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_app(c: &mut Canvas, icons: &mut Icons, k: f32, m: &Metrics, geo: Geo, app: &App, scale: f32, u: f32, len: f32, model: &Model, hover: bool) {
    let p = c.pal;
    let size = m.icon * scale;
    let t = model.bounces.iter().find(|b| b.0 == app.key).map_or(-1.0, |b| b.1);
    let lift = dock::bounce(t) * m.icon * 1.2;
    // The icon grows away from the edge from a fixed baseline.
    let v = m.gap + (m.thick - m.icon) / 2.0 + lift;
    let r = geo.rect(u + (len - size) / 2.0, size, v, size);
    if hover && scale < 1.05 {
        c.fill_rrect(geo.rect(u + 3.0, len - 6.0, m.gap + 5.0, m.thick - 10.0), 6.0, p.control);
    }
    let px = (m.icon * m.max * k).ceil() as u32;
    match icons.get(c, &app.icon, px) {
        Some(b) => c.image(&b, r, size * 0.12, 1.0),
        None => {
            c.fill_rrect(r, size * 0.22, p.control);
            let ch: String = app.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            c.text(&ch, r, Font::ui(size * 0.5).semibold().center(), p.fg);
        }
    }
    if app.wins.is_empty() {
        return;
    }
    let focused = app.wins.iter().any(|&i| model.wins.get(i).is_some_and(|w| w.hwnd == model.fg));
    let accent = if p.accent == Color::WHITE { p.fg } else { p.accent };
    let (w, col) = if focused { (16.0, accent) } else { (4.0, p.fg2) };
    let ind = geo.rect(u + (len - w) / 2.0, w, m.gap + 3.0, 3.0);
    c.fill_rrect(ind, 1.5, col);
}

fn draw_art(c: &Canvas, cache: &mut Option<(u64, u32, ID2D1Bitmap1)>, ms: &MediaState, r: Rect) {
    let Some(a) = &ms.art else {
        c.fill_rrect(r, 6.0, c.pal.control);
        c.icon('\u{E8D6}', r, 14.0, c.pal.fg2);
        return;
    };
    let gen_ = c.gpu.generation;
    if cache.as_ref().is_none_or(|x| x.0 != a.key || x.1 != gen_) {
        *cache = c.bitmap_from_bgra(a.w, a.h, &a.bgra).map(|b| (a.key, gen_, b));
    }
    if let Some((_, _, b)) = cache {
        c.image(b, r, 6.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_centres_and_chains() {
        let (u0, l) = layout(1000.0, &[(Hit::Pad, 10.0), (Hit::Start, 40.0), (Hit::App(0), 50.0), (Hit::Pad, 100.0)]);
        assert_eq!(u0, 400.0);
        assert_eq!(l[1], (Hit::Start, 410.0, 40.0));
        assert_eq!(l[2], (Hit::App(0), 450.0, 50.0));
        assert_eq!(l[3].1 + l[3].2, 600.0);
        let (u0, _) = layout(100.0, &[(Hit::Pad, 300.0)]);
        assert_eq!(u0, 0.0, "too long: starts at the edge");
    }

    #[test]
    fn geo_maps_every_edge() {
        let g = |edge| Geo { edge, mon: (1920.0, 1080.0) };
        assert_eq!(g(Edge::Bottom).rect(100.0, 50.0, 0.0, 48.0), Rect::new(100.0, 1032.0, 50.0, 48.0));
        assert_eq!(g(Edge::Left).rect(100.0, 50.0, 0.0, 48.0), Rect::new(0.0, 100.0, 48.0, 50.0));
        assert_eq!(g(Edge::Right).rect(100.0, 50.0, 6.0, 48.0), Rect::new(1866.0, 100.0, 48.0, 50.0));
        assert_eq!(g(Edge::Left).main_len(), 1080.0);
        assert_eq!(g(Edge::Bottom).main_of(3.0, 4.0), 3.0);
        assert_eq!(g(Edge::Right).main_of(3.0, 4.0), 4.0);
    }
}
