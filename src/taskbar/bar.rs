//! One taskbar window per display: an inverted notch hanging from the screen edge (concave outer corners)
//! or a floating pill, along the bottom / left / right. Content along the main axis: Start, pinned + running
//! apps (dock magnification, launch bounce, running dot / focused line), divider, now playing (art +
//! play/pause), Wi-Fi, volume, tray overflow, clock + date, notification bell.
//!
//! Dock magnification: icons near the pointer grow (raised cosine, springs), the row grows away from the
//! pointer and the bar body grows away from the edge on its own spring (flat over the whole row), never less
//! than the largest icon, so icons never stick out of it. The hovered app's name shows in a tooltip past the
//! bar. The window is sized once for the fully magnified bar, launch hops and the tooltip (never resized per
//! frame); a window region limits clicks (and drawing) to the shape as drawn (rounded), the edge gap under a
//! floating pill, the material's shadow beside and under the body, hopping icons and the tooltip, so the room
//! above the resting bar stays click-through. Hidden states: `Gone` (a
//! fullscreen app in front) and `Strip` (a maximized window in front, or auto-hide on the side): a 2 px line on
//! the edge that brings the bar back when the pointer touches it.

use super::apps::{App, Win};
use super::dock::{self, Dock};
use super::icons::Icons;
use super::status::Status;
use crate::event::MediaState;
use crate::gfx::controls::Tooltip;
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
/// Gap between the bar and the name tooltip, and the tooltip's widest size.
const LABEL_GAP: f32 = 8.0;
const LABEL_W: f32 = 220.0;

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
    /// A window preview is up: no name tooltip under it.
    pub preview: bool,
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
    /// The body as last drawn (grown with the icons) plus the gap down to the screen edge, monitor-local DIPs.
    reach: Rect,
    /// Window region pieces (window px): applied, and the ones the last frame drew into.
    rgn: Vec<Piece>,
    last: Vec<Piece>,
    /// Extra room the material paints into (Glass shadow), DIPs.
    halo: f32,
    appbar: bool,
    /// Window rect (screen px) last placed.
    rect: RECT,
    /// Monitor-local DIP of the window's top-left.
    origin: (f32, f32),
    art: Option<(u64, u32, ID2D1Bitmap1)>,
    /// Unmagnified segments from the last `aim`.
    base: Vec<(Hit, f32)>,
    /// Measured text widths: (time, date, clock width) and (app name, tooltip size).
    clock_w: (String, String, f32),
    tip: (String, (f32, f32)),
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
            reach: Rect::default(),
            rgn: Vec::new(),
            last: Vec::new(),
            halo: material::halo(s),
            appbar: false,
            rect: RECT::default(),
            origin: (0.0, 0.0),
            art: None,
            base: Vec::new(),
            clock_w: Default::default(),
            tip: Default::default(),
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

    /// Unmagnified segments along the main axis for the current state. The clock is measured only when its
    /// text changes (once a minute), not every animation frame.
    fn segments(&mut self, gpu: &Gpu, m: &Metrics, model: &Model) -> Vec<(Hit, f32)> {
        let mut v = vec![(Hit::Pad, PAD), (Hit::Start, m.cell)];
        v.extend((0..self.apps.len()).map(|i| (Hit::App(i), m.cell)));
        v.push((Hit::Divider, 13.0));
        if model.media.is_some() {
            v.push((Hit::Art, m.cell * 0.8));
            v.push((Hit::PlayPause, m.cell * 0.66));
        }
        v.push((Hit::Net, m.cell * 0.72));
        v.push((Hit::Volume, m.cell * 0.72));
        v.push((Hit::Tray, m.cell * 0.6));
        let clock = if self.geo.horizontal() {
            let st = model.status;
            if self.clock_w.0 != st.time || self.clock_w.1 != st.date {
                let c = Canvas::new(gpu, self.material.palette(), 0.0);
                let w = c.measure(&st.time, Font::ui(12.5).semibold()).0.max(c.measure(&st.date, Font::ui(11.5)).0) + 20.0;
                self.clock_w = (st.time.clone(), st.date.clone(), w);
            }
            self.clock_w.2
        } else {
            m.cell
        };
        v.push((Hit::Clock, clock));
        v.push((Hit::Bell, m.cell * 0.72));
        v.push((Hit::Pad, PAD));
        v
    }

    /// Lays the bar out and re-aims magnification at the pointer, or at app `hold` while its preview is up
    /// and the pointer is off the bar (the bar stays grown under the preview it anchors). Targets come from the
    /// unmagnified centres, so the effect does not feed back on itself.
    pub fn aim(&mut self, gpu: &Gpu, m: &Metrics, model: &Model, hold: Option<usize>) {
        self.base = self.segments(gpu, m, model);
        let (_, l) = layout(self.geo.main_len(), &self.base);
        let centers: Vec<f32> = l.iter().filter(|s| matches!(s.0, Hit::App(_))).map(|s| s.1 + s.2 / 2.0).collect();
        let p = self.pointer.map(|(x, y)| self.geo.main_of(x, y)).or(hold.and_then(|i| centers.get(i).copied()));
        let p = p.filter(|_| m.max > 1.0 && self.shown == Shown::Shown);
        self.dock.aim(&centers, p, m.cell, m.max);
    }

    /// Places the window for the current state and draws it (after `aim`).
    pub fn render(&mut self, gpu: &Gpu, icons: &mut Icons, m: &Metrics, model: &Model) -> Result<()> {
        if self.shown == Shown::Gone {
            self.win.hide();
            self.rect = RECT::default();
            return Ok(());
        }
        let pal = self.material.palette();
        let geo = self.geo;
        let scales: Vec<f32> = self.base.iter().map(|s| if let Hit::App(i) = s.0 { self.dock.scale(i) } else { 1.0 }).collect();
        let notch = model.settings.taskbar.style == TaskbarStyle::Notch;
        let ear = if notch { EAR } else { 0.0 };
        let f = frame(geo, m, &self.base, &scales, self.dock.body_scale(), self.dock.anchor(), ear, self.halo);
        let strip = self.shown == Shown::Strip;
        let wr = if strip { geo.rect(f.row.0, f.row.1, 0.0, 2.0 / self.k) } else { f.window };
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
            // Region pieces are window-relative: the old ones mean nothing after a move.
            self.last.clear();
        }
        self.origin = ((px.left - self.mon.left) as f32 / self.k, (px.top - self.mon.top) as f32 / self.k);
        // Hit spots reach the screen edge: a pointer thrown against the edge (the floating pill's gap) still hits.
        self.hits = f
            .lay
            .iter()
            .filter(|s| s.0.clickable())
            .map(|&(h, u, l)| (geo.rect(u, l, 0.0, m.gap + if let Hit::App(_) = h { f.thick } else { m.thick }), h))
            .collect();
        if strip {
            self.set_region(None);
            let line = geo.rect(f.row.0 + f.row.1 * 0.3, f.row.1 * 0.4, 0.0, 2.0 / self.k);
            let o = self.origin;
            return self.win.draw(gpu, pal, |c| {
                c.set_transform(1.0, -o.0, -o.1);
                c.fill_rect(line, pal.fg3.alpha(0.5));
            });
        }
        let body = f.body;
        self.reach = geo.rect(f.start, f.len, 0.0, m.gap + f.thick);
        let hover = self.pointer.and_then(|(x, y)| self.hit(x, y));
        // Name tooltip past the bar, beside the hovered app.
        let label = match hover {
            Some(Hit::App(i)) if !model.preview && !self.apps[i].name.is_empty() => {
                let cell = self.hits.iter().find(|h| h.1 == Hit::App(i)).map_or(body, |h| h.0);
                if self.tip.0 != self.apps[i].name {
                    let c = Canvas::new(gpu, pal, 0.0);
                    self.tip = (self.apps[i].name.clone(), Tooltip::size(&c, &self.apps[i].name));
                }
                let (w, h) = self.tip.1;
                Some((i, tip_rect(geo, cell, (w.min(LABEL_W), h), wr)))
            }
            _ => None,
        };
        let lifts: Vec<f32> = self.apps.iter().map(|a| model.bounces.iter().find(|b| b.0 == a.key).map_or(0.0, |b| dock::bounce(b.1) * m.icon)).collect();
        let radius = if notch { 18.0 } else { (m.thick / 2.0).min(20.0) } * (model.settings.appearance.corners / 100.0).clamp(0.2, 1.0);
        // Clicks (and drawing) only where something is drawn.
        let (o, k) = (self.origin, self.k);
        let px = |r: Rect| region_px(r, o, k);
        let rr = if notch { radius.min(body.w / 2.0).min(body.h) } else { radius.min(body.w / 2.0).min(body.h / 2.0) }.max(0.0);
        let rad = (rr * k).round() as i32;
        let mut pieces = vec![if notch {
            // Hangs from the edge: only the corners away from it are round.
            Piece::Round(px(geo.rect(f.start, f.len, m.gap - rr, f.thick + rr)), rad)
        } else {
            Piece::Round(px(body), rad)
        }];
        let e = ear.min(f.thick / 2.0);
        if e > 0.0 && self.halo == 0.0 {
            // Concave ears: the square beside the body at the edge, less the circle that carves it.
            let end = f.start + f.len;
            let round = |r: Rect| RECT { left: ((r.x - o.0) * k).round() as i32, top: ((r.y - o.1) * k).round() as i32, right: ((r.r() - o.0) * k).round() as i32, bottom: ((r.b() - o.1) * k).round() as i32 };
            pieces.push(Piece::Ear(px(geo.rect(f.start - e, e, m.gap, e)), round(geo.rect(f.start - 2.0 * e, 2.0 * e, m.gap, 2.0 * e))));
            pieces.push(Piece::Ear(px(geo.rect(end, e, m.gap, e)), round(geo.rect(end, 2.0 * e, m.gap, 2.0 * e))));
        }
        // The edge gap under a floating pill, and the material's shadow beside and under the body (never above
        // it, where the room for the magnified bar stays click-through).
        let side = if self.halo > 0.0 { self.halo + e } else { 0.0 };
        let foot = m.gap + if self.halo > 0.0 { (f.thick - rr).max(e) } else { 0.0 };
        if foot > 0.0 {
            pieces.push(Piece::Rect(px(geo.rect(f.start - side, f.len + 2.0 * side, 0.0, foot))));
        }
        // Launch hops rise past the body.
        for (&(h, u, len), &s) in f.lay.iter().zip(&f.scales) {
            if let Hit::App(i) = h
                && lifts[i] > 0.0
            {
                pieces.push(Piece::Rect(px(icon_rect(geo, m, u, len, s, lifts[i]).inset(-1.0, -1.0))));
            }
        }
        if let Some((_, l)) = label {
            pieces.push(Piece::Rect(px(l)));
        }
        self.set_region(Some(pieces));
        self.material.pointer(self.pointer);
        let (o, mon, k) = (self.origin, self.mon, self.k);
        let (lay, scales) = (f.lay, f.scales);
        let apps = &self.apps;
        let material = &mut self.material;
        let art = &mut self.art;
        self.win.draw(gpu, pal, |c| {
            c.set_transform(1.0, -o.0, -o.1);
            let Some(g) = c.island_geometry(body, radius, notch, ear, geo.edge) else { return };
            // Our transform makes drawing space monitor-local DIPs, so DIP (0, 0) is the monitor's corner.
            material.paint(c, &Backdrop { shape: &g, body, monitor: mon, origin: (mon.left, mon.top), k, time: c.time });
            let p = c.pal;
            for (&(h, u, len), &s) in lay.iter().zip(&scales) {
                let cell = geo.rect(u, len, m.gap, m.thick);
                if hover == Some(h) && !matches!(h, Hit::App(_)) {
                    c.fill_rrect(cell.inset(3.0, 6.0), 6.0, p.control);
                }
                match h {
                    Hit::Start => draw_start(c, cell.center_square(m.icon * 0.72), p.fg),
                    Hit::App(i) => draw_app(c, icons, k, m, geo, &apps[i], s, u, len, lifts[i], model, hover == Some(h)),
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
            if let Some((i, r)) = label {
                Tooltip::at(c, r, &apps[i].name, 1.0);
            }
        })
    }

    /// Limits clicks (and drawing) to `pieces` (window px) plus what the previous frame drew, so a shrinking
    /// body is never clipped for a frame; `None` = the whole window. Applied only when it changes.
    fn set_region(&mut self, pieces: Option<Vec<Piece>>) {
        let whole = pieces.is_none();
        let now = pieces.unwrap_or_default();
        let mut want = now.clone();
        want.extend(self.last.iter().filter(|r| !now.contains(r)));
        self.last = now;
        if !whole && want == self.rgn {
            return;
        }
        unsafe {
            let rgn = (!whole).then(|| {
                let g = CreateRectRgn(0, 0, 0, 0);
                for p in &want {
                    let x = p.rgn();
                    let _ = CombineRgn(Some(g), Some(g), Some(x), RGN_OR);
                    let _ = DeleteObject(x.into());
                }
                g
            });
            // The system owns the region from here on, unless the call failed.
            if SetWindowRgn(self.win.hwnd, rgn, false) == 0
                && let Some(g) = rgn
            {
                let _ = DeleteObject(g.into());
            }
        }
        self.rgn = if whole { Vec::new() } else { want };
    }

    /// The region still holds the previous frame's pieces: one more frame trims it.
    pub fn region_pending(&self) -> bool {
        self.rgn.len() != self.last.len()
    }

    /// The pointer is on the bar as drawn, or in the gap below it down to the screen edge (a strip counts
    /// whole; the room above the body does not).
    pub fn over(&self, x: f32, y: f32) -> bool {
        self.shown == Shown::Strip || self.reach.contains(x, y)
    }

    pub fn material_animating(&self) -> bool {
        self.material.animating()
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

}

impl Drop for Bar {
    fn drop(&mut self) {
        if self.appbar {
            let mut d = self.appbar_data();
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut d) };
        }
    }
}

/// One piece of the window region, window px.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Piece {
    Rect(RECT),
    /// Rounded rect with this corner radius.
    Round(RECT, i32),
    /// A concave ear: the square less the ellipse in the second rect.
    Ear(RECT, RECT),
}

impl Piece {
    fn rgn(&self) -> HRGN {
        unsafe {
            match *self {
                Piece::Rect(r) => CreateRectRgn(r.left, r.top, r.right, r.bottom),
                Piece::Round(r, rad) => CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, rad * 2, rad * 2),
                Piece::Ear(r, e) => {
                    let g = CreateRectRgn(r.left, r.top, r.right, r.bottom);
                    let x = CreateEllipticRgn(e.left, e.top, e.right, e.bottom);
                    let _ = CombineRgn(Some(g), Some(g), Some(x), RGN_DIFF);
                    let _ = DeleteObject(x.into());
                    g
                }
            }
        }
    }
}

/// One frame of the bar along its edge, monitor-local DIPs.
#[derive(Debug)]
pub struct Frame {
    /// Window extent: the fully magnified bar, launch hops, the tooltip and the material's halo. It only moves
    /// when the layout does (apps, media, clock text), never with the effect.
    pub window: Rect,
    /// Unmagnified row: (start, length).
    pub row: (f32, f32),
    /// Segments as drawn: (hit, u, len), and the scale each is drawn at.
    pub lay: Vec<(Hit, f32, f32)>,
    pub scales: Vec<f32>,
    /// The body as drawn: main-axis start and length, thickness (grown away from the edge), rect.
    pub start: f32,
    pub len: f32,
    pub thick: f32,
    pub body: Rect,
}

/// Lays out one frame. `scales` per segment, `grow` the body's magnification (at least the largest scale),
/// `anchor` the dock's anchor, `ear` / `halo` what the shape and the material draw past the body.
#[allow(clippy::too_many_arguments)]
pub fn frame(geo: Geo, m: &Metrics, base: &[(Hit, f32)], scales: &[f32], grow: f32, anchor: Option<f32>, ear: f32, halo: f32) -> Frame {
    let main = geo.main_len();
    let (u0, _) = layout(main, base);
    let lens: Vec<f32> = base.iter().map(|s| s.1).collect();
    let rest: f32 = lens.iter().sum();
    let grown: f32 = lens.iter().zip(scales).map(|(l, s)| l * s).sum();
    // A row that cannot grow on the screen (long vertical bars) grows only as far as there is room.
    let q = if grown > rest { ((main - rest).max(0.0) / (grown - rest)).min(1.0) } else { 1.0 };
    let scales: Vec<f32> = scales.iter().map(|s| 1.0 + (s - 1.0) * q).collect();
    let grown = rest + (grown - rest) * q;
    // Kept on the screen where the magnified row would run past an end.
    let start = dock::anchored_start(u0, &lens, &scales, anchor).min(main - grown).max(0.0);
    let mut u = start;
    let lay = base
        .iter()
        .zip(&scales)
        .map(|(&(h, l), &s)| {
            let r = (h, u, l * s);
            u += l * s;
            r
        })
        .collect();
    let thick = m.thick + (grow - 1.0) * m.icon;
    let side = dock::max_extra(m.cell, m.max) + ear + halo;
    let (a, b) = ((u0 - side).max(0.0), (u0 + rest + side).min(main));
    let room = (LABEL_GAP + if geo.horizontal() { 24.0 } else { LABEL_W }).max(dock::max_lift(m.icon));
    let window = geo.rect(a, b - a, 0.0, m.gap + m.thick + (m.max - 1.0) * m.icon + room + halo);
    Frame { window, row: (u0, rest), lay, scales, start, len: u - start, thick, body: geo.rect(start, u - start, m.gap, thick) }
}

/// An app icon in its segment `u..u+len`: grown `scale` times away from the edge from a fixed baseline, lifted
/// `lift` DIPs by a launch hop.
fn icon_rect(geo: Geo, m: &Metrics, u: f32, len: f32, scale: f32, lift: f32) -> Rect {
    let size = m.icon * scale;
    geo.rect(u + (len - size) / 2.0, size, m.gap + (m.thick - m.icon) / 2.0 + lift, size)
}

/// The name tooltip of size `wh` past the bar beside app spot `cell`, kept inside the window `win`.
fn tip_rect(geo: Geo, cell: Rect, (w, h): (f32, f32), win: Rect) -> Rect {
    let r = match geo.edge {
        Edge::Bottom => Rect::new(cell.cx() - w / 2.0, cell.y - LABEL_GAP - h, w, h),
        Edge::Top => Rect::new(cell.cx() - w / 2.0, cell.b() + LABEL_GAP, w, h),
        Edge::Left => Rect::new(cell.r() + LABEL_GAP, cell.cy() - h / 2.0, w, h),
        Edge::Right => Rect::new(cell.x - LABEL_GAP - w, cell.cy() - h / 2.0, w, h),
    };
    Rect { x: r.x.min(win.r() - w).max(win.x), y: r.y.min(win.b() - h).max(win.y), ..r }
}

/// Monitor-local DIP rect -> window px for the region, rounded outwards (`o` = window origin in DIPs).
fn region_px(r: Rect, o: (f32, f32), k: f32) -> RECT {
    RECT {
        left: ((r.x - o.0) * k).floor() as i32,
        top: ((r.y - o.1) * k).floor() as i32,
        right: ((r.r() - o.0) * k).ceil() as i32,
        bottom: ((r.b() - o.1) * k).ceil() as i32,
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
fn draw_app(c: &mut Canvas, icons: &mut Icons, k: f32, m: &Metrics, geo: Geo, app: &App, scale: f32, u: f32, len: f32, lift: f32, model: &Model, hover: bool) {
    let p = c.pal;
    let size = m.icon * scale;
    let r = icon_rect(geo, m, u, len, scale, lift);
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
    fn region_rounds_outwards() {
        let r = region_px(Rect::new(10.2, 20.5, 30.0, 10.0), (10.0, 20.0), 1.5);
        assert_eq!(r, RECT { left: 0, top: 0, right: 46, bottom: 16 });
    }

    fn inside(a: Rect, b: Rect) -> bool {
        let e = 1e-2;
        a.x >= b.x - e && a.y >= b.y - e && a.r() <= b.r() + e && a.b() <= b.b() + e
    }

    /// Sweeps the pointer along the bar with lagging springs, then lets it go: the window never moves, and the
    /// body, the hopping icons, the ears / shadow and the tooltip always fit in it.
    #[test]
    fn frame_fits_its_window() {
        let base = |apps: usize, clock: f32| {
            let mut v = vec![(Hit::Pad, PAD), (Hit::Start, CELL)];
            v.extend((0..apps).map(|i| (Hit::App(i), CELL)));
            v.extend([(Hit::Divider, 13.0), (Hit::Clock, clock), (Hit::Bell, 35.0), (Hit::Pad, PAD)]);
            v
        };
        // (edge, monitor DIPs, apps): a vertical bar at 150 % whose row already fills the screen.
        let cases = [(Edge::Bottom, (1920.0, 1080.0), 8), (Edge::Left, (1280.0, 720.0), 11), (Edge::Right, (1920.0, 1080.0), 6)];
        // (gap, ear, halo): notch, notch + Glass, floating pill + Glass.
        let looks = [(0.0, EAR, 0.0), (0.0, EAR, 8.0), (6.0, 0.0, 8.0)];
        for (edge, mon, n) in cases {
            for (gap, ear, halo) in looks {
                for max in [1.4, 2.0] {
                    let geo = Geo { edge, mon };
                    let m = Metrics { thick: THICK, cell: CELL, icon: ICON, gap, max };
                    let b = base(n, if geo.horizontal() { 70.0 } else { CELL });
                    let (_, l) = layout(geo.main_len(), &b);
                    let centers: Vec<f32> = l.iter().filter(|s| matches!(s.0, Hit::App(_))).map(|s| s.1 + s.2 / 2.0).collect();
                    let mut d = Dock::default();
                    let mut window = None;
                    let mut check = |d: &Dock, at: &str| {
                        let scales: Vec<f32> = b.iter().map(|s| if let Hit::App(i) = s.0 { d.scale(i) } else { 1.0 }).collect();
                        let f = frame(geo, &m, &b, &scales, d.body_scale(), d.anchor(), ear, halo);
                        let w = *window.get_or_insert(f.window);
                        let ctx = format!("{edge:?} gap {gap} ear {ear} halo {halo} max {max} {at}");
                        assert_eq!(f.window, w, "window moved: {ctx}");
                        assert!(inside(w, Rect::new(0.0, 0.0, mon.0, mon.1)), "window on the monitor: {ctx}");
                        assert!(inside(f.body, w), "body in the window: {ctx}");
                        let past = ear + halo;
                        let shape = geo.rect((f.start - past).max(0.0), (f.start + f.len + past).min(geo.main_len()) - (f.start - past).max(0.0), 0.0, gap + f.thick + halo);
                        assert!(inside(shape, w), "ears and shadow in the window: {ctx}");
                        let mut u = f.start;
                        for (&(h, su, len), &s) in f.lay.iter().zip(&f.scales) {
                            assert!((su - u).abs() < 1e-3 && len > 0.0, "ordered and chained: {ctx}");
                            u = su + len;
                            if let Hit::App(i) = h {
                                let icon = icon_rect(geo, &m, su, len, s, 0.0);
                                assert!(inside(icon, f.body), "icon {i} in the body: {ctx}");
                                assert!(inside(icon_rect(geo, &m, su, len, s, dock::max_lift(ICON)), w), "hop in the window: {ctx}");
                                let cell = geo.rect(su, len, 0.0, gap + f.thick);
                                assert!(inside(tip_rect(geo, cell, (LABEL_W, 24.0), w), w), "tooltip in the window: {ctx}");
                            }
                        }
                    };
                    let mut p = -60.0;
                    while p < geo.main_len() + 60.0 {
                        d.aim(&centers, Some(p), m.cell, max);
                        d.step(1.0 / 60.0);
                        check(&d, &format!("pointer {p}"));
                        p += 7.0;
                    }
                    d.aim(&centers, None, m.cell, max);
                    while d.step(1.0 / 60.0) {
                        check(&d, "springing back");
                    }
                    check(&d, "at rest");
                }
            }
        }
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
