//! Bar layout mode: a full-width top bar reserved with `SHAppBarMessage(ABE_TOP)` so maximized windows start
//! below it; the island floats in its centre. Left zone: the focused app's name (its menus via UI Automation
//! come later), then left items; right zone: items added by features with `ctx.island.set_bar_item`.

use crate::app::Ctx;
use crate::gfx::draw::Edge;
use crate::gfx::material::{Backdrop, Material};
use crate::gfx::{Canvas, Font, Gpu, Rect};
use crate::window::{Opts, Window};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows::core::Result;

/// AppBar notifications arrive as `Input::App(WM_APPBAR, ABN_*, lparam)`.
pub const WM_APPBAR: u32 = WM_APP + 0x40;
pub const OWNER: &str = "island.bar";

/// Something shown in the bar's left or right zone.
pub trait BarItem {
    /// Width in DIPs.
    fn width(&self) -> f32;
    fn draw(&self, c: &mut Canvas, r: Rect);
    fn on_click(&mut self, _ctx: &mut Ctx) {}
}

pub struct Bar {
    win: Window,
    mon: RECT,
    h_px: i32,
    /// Registered as an AppBar (ABM_NEW): only while shown, so a hidden bar reserves no space.
    registered: bool,
    /// Item hit rects (bar-local DIPs) from the last draw, with the item index.
    pub hits: Vec<(Rect, usize)>,
    /// `WDA_EXCLUDEFROMCAPTURE` is set (the material paints a live capture of what is under the bar).
    excluded: bool,
}

impl Bar {
    pub fn new(gpu: &Gpu, mon: RECT, h_px: i32) -> Result<Self> {
        let win = Window::new(gpu, Opts { owner: OWNER, topmost: true, click_through: false, parent: None })?;
        let mut b = Bar { win, mon, h_px, registered: false, hits: Vec::new(), excluded: false };
        b.show(true)?;
        Ok(b)
    }

    fn data(&self) -> APPBARDATA {
        APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.win.hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() }
    }

    fn register(&mut self, on: bool) {
        if on != self.registered {
            let mut d = self.data();
            unsafe { SHAppBarMessage(if on { ABM_NEW } else { ABM_REMOVE }, &mut d) };
            self.registered = on;
        }
    }

    /// Device lost: new swapchain on the new device.
    pub fn rebuild(&mut self, gpu: &Gpu) -> Result<()> {
        self.win.surface.rebuild(gpu)
    }

    /// (Re)claims the top band; also after `ABN_POSCHANGED` and Explorer restarts.
    pub fn reserve(&mut self) -> Result<()> {
        let mut d = APPBARDATA { uEdge: ABE_TOP, rc: RECT { bottom: self.mon.top + self.h_px, ..self.mon }, ..self.data() };
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            d.rc.bottom = d.rc.top + self.h_px;
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
        crate::trace!("bar: reserved {},{} {}x{}", d.rc.left, d.rc.top, d.rc.right - d.rc.left, d.rc.bottom - d.rc.top);
        self.win.place(d.rc)
    }

    /// Hidden = unregistered too, so maximized windows get the top band back.
    pub fn show(&mut self, on: bool) -> Result<()> {
        self.register(on);
        if !on {
            self.win.hide();
            return Ok(());
        }
        self.reserve()
    }

    pub fn draw(&mut self, gpu: &Gpu, material: &mut dyn Material, app: &str, items: &[(bool, &'static str, Box<dyn BarItem>)]) -> Result<()> {
        if material.exclude_from_capture() != self.excluded {
            self.excluded = !self.excluded;
            use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
            unsafe {
                let _ = SetWindowDisplayAffinity(self.win.hwnd, if self.excluded { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
            }
        }
        let k = self.win.scale();
        let mon = self.mon;
        let (w, h) = ((self.mon.right - self.mon.left) as f32 / k, self.h_px as f32 / k);
        let mut hits = Vec::new();
        self.win.draw(gpu, material.palette(), |c| {
            let full = Rect::new(0.0, 0.0, w, h);
            if let Some(g) = c.island_geometry(full, 0.0, false, 0.0, Edge::Top) {
                let t = c.time;
                material.paint(c, &Backdrop { shape: &g, body: full, monitor: mon, origin: (mon.left, mon.top), k, time: t });
            }
            let p = c.pal;
            let f = Font::ui(13.0).semibold();
            let tw = c.measure(app, f).0.min(w * 0.3);
            c.text(app, Rect::new(16.0, 0.0, tw + 2.0, h), f, p.fg);
            let (mut lx, mut rx) = (16.0 + tw + 16.0, w - 16.0);
            for (i, (left, _, it)) in items.iter().enumerate() {
                let iw = it.width();
                let r = if *left {
                    lx += iw + 12.0;
                    Rect::new(lx - iw - 12.0, 0.0, iw, h)
                } else {
                    rx -= iw + 12.0;
                    Rect::new(rx + 12.0, 0.0, iw, h)
                };
                it.draw(c, r);
                hits.push((r, i));
            }
        })?;
        self.hits = hits;
        Ok(())
    }

    /// Bar-local DIPs from client px.
    pub fn local(&self, x: i32, y: i32) -> (f32, f32) {
        let k = self.win.scale();
        (x as f32 / k, y as f32 / k)
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.register(false);
    }
}
