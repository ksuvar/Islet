//! Island geometry: target sizes per state, placement of the body inside the window's surface, corner radii.
//! All values are DIPs at 100 % "size"; the window code multiplies by monitor DPI x appearance.size.

use crate::gfx::anim::SpringCfg;
use crate::gfx::draw::{Edge, Rect};
use crate::settings::{Position, Settings, Shape};

pub const PILL_W: f32 = 212.0;
pub const PILL_H: f32 = 36.0;
/// Resting pill when the island sits on the left/right side (upright).
pub const SIDE_PILL: (f32, f32) = (PILL_H, 120.0);
pub const NOTICE: (f32, f32) = (380.0, 68.0);
pub const TABBAR_H: f32 = 44.0;
/// Slim strip under maximized windows (pill width x this), flush with the top edge.
pub const SLIM_H: f32 = 4.0;
/// Handle bar over fullscreen apps, flush with the top edge.
pub const HANDLE: (f32, f32) = (120.0, 4.0);
/// Concave corner radius where a notch meets the screen edge.
pub const EAR: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Resting,
    Hud,
    Notice,
    Card,
    Slim,
    Handle,
}

#[derive(Clone, Debug)]
pub struct Cfg {
    pub position: Position,
    pub notch: bool,
    /// Gap between screen edge and body (0 for the notch).
    pub gap: f32,
    pub margin: f32,
    pub side_frac: f32,
    /// appearance.size / 100.
    pub size_k: f32,
    /// appearance.open_size / 100 (card only).
    pub open_k: f32,
    /// appearance.corners / 100.
    pub corners: f32,
    pub spring: SpringCfg,
    pub blend: SpringCfg,
    pub open_delay_ms: u32,
    pub reverse_scroll: bool,
    /// Session safe mode: the pill and card show a "Safe mode" badge.
    pub safe: bool,
    /// Room the material paints around the body (Glass shadow), DIPs.
    pub halo: f32,
}

impl Cfg {
    pub fn from(s: &Settings) -> Self {
        let notch = s.appearance.shape == Shape::Notch;
        Self {
            position: s.island.position,
            notch,
            gap: if notch { 0.0 } else { s.appearance.top_gap.clamp(0.0, 64.0) },
            margin: s.island.edge_margin.clamp(0.0, 2000.0),
            side_frac: (s.island.side_height / 100.0).clamp(0.0, 1.0),
            size_k: (s.appearance.size / 100.0).clamp(0.5, 2.5),
            open_k: (s.appearance.open_size / 100.0).clamp(0.6, 2.0),
            corners: (s.appearance.corners / 100.0).clamp(0.0, 1.0),
            spring: SpringCfg::ISLAND.tuned(s),
            blend: SpringCfg::SMOOTH.tuned(s),
            open_delay_ms: s.island.open_delay_ms.min(5000),
            reverse_scroll: s.island.reverse_scroll,
            safe: s.runtime.safe_mode,
            halo: crate::gfx::material::halo(s),
        }
    }

    pub fn side(&self) -> bool {
        matches!(self.position, Position::LeftSide | Position::RightSide)
    }

    pub fn edge(&self) -> Edge {
        match self.position {
            Position::LeftSide => Edge::Left,
            Position::RightSide => Edge::Right,
            _ => Edge::Top,
        }
    }

    pub fn ear(&self) -> f32 {
        if self.notch { EAR } else { 0.0 }
    }

    /// Corner radius for a body of height `h` in `state` ("corners" 0 % = nearly square).
    pub fn radius(&self, state: State, w: f32, h: f32) -> f32 {
        let full = match state {
            State::Resting | State::Hud | State::Slim | State::Handle => w.min(h) / 2.0,
            State::Notice => 26.0,
            State::Card => 32.0 * self.open_k,
        };
        4.0 + (full - 4.0).max(0.0) * self.corners
    }

    /// Body rect inside a surface of `surf` DIPs.
    pub fn body(&self, surf: (f32, f32), w: f32, h: f32) -> Rect {
        let (sw, sh) = surf;
        let e = self.ear();
        match self.position {
            Position::Center => Rect::new((sw - w) / 2.0, self.gap, w, h),
            Position::Left => Rect::new(e + self.margin, self.gap, w, h),
            Position::Right => Rect::new(sw - e - self.margin - w, self.gap, w, h),
            Position::LeftSide => Rect::new(self.gap, (sh - h) / 2.0, w, h),
            Position::RightSide => Rect::new(sw - self.gap - w, (sh - h) / 2.0, w, h),
        }
    }

    /// Surface size able to hold the biggest body `max` (plus ears, margin and an AA border).
    pub fn surface_size(&self, max: (f32, f32)) -> (f32, f32) {
        let e = self.ear();
        let pad = 4.0 + 2.0 * self.halo;
        if self.side() {
            (max.0 + self.gap + pad, max.1.max(SIDE_PILL.1) + 2.0 * e + pad)
        } else {
            let margin = if self.position == Position::Center { 0.0 } else { self.margin };
            (max.0 + 2.0 * e + margin + pad, max.1 + self.gap + pad)
        }
    }

    /// Area the window must cover for `body`: the drawn shape (ears included) plus the strip between the
    /// body and the screen edge, so pushing the pointer against the edge counts as hovering.
    pub fn window_area(&self, body: Rect, surf: (f32, f32)) -> Rect {
        let (e, h) = (self.ear() + 1.0 + self.halo, self.halo);
        match self.edge() {
            Edge::Left => Rect::new(0.0, body.y - e, body.r() + 1.0 + h, body.h + 2.0 * e),
            Edge::Right => Rect::new(body.x - 1.0 - h, body.y - e, surf.0 - body.x + 1.0 + h, body.h + 2.0 * e),
            _ => Rect::new(body.x - e, 0.0, body.w + 2.0 * e, body.b() + 1.0 + h),
        }
    }

    /// Where an open card takes clicks (surface DIPs): a rounded rect (`.1` = its corner radius) and, for
    /// the notch, the strip holding the concave ears. 1 DIP of slack keeps the anti-aliased rim whole.
    /// The gap above a floating card and the transparent corners stay click-through.
    pub fn hit_shape(&self, body: Rect, radius: f32) -> (Rect, f32, Option<Rect>) {
        let b = Rect::new(body.x - 1.0, body.y - 1.0, body.w + 2.0, body.h + 2.0);
        let r = radius + 1.0;
        if !self.notch {
            return (b, r, None);
        }
        // The notch hangs from the edge: square corners there (round rect pushed past the edge) + the ears.
        let e = self.ear() + 1.0;
        match self.edge() {
            Edge::Left => (Rect::new(b.x - r, b.y, b.w + r, b.h), r, Some(Rect::new(b.x, b.y - e, e, b.h + 2.0 * e))),
            Edge::Right => (Rect::new(b.x, b.y, b.w + r, b.h), r, Some(Rect::new(b.r() - e, b.y - e, e, b.h + 2.0 * e))),
            _ => (Rect::new(b.x, b.y - r, b.w, b.h + r), r, Some(Rect::new(b.x - e, b.y, b.w + 2.0 * e, e))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_fits_surface() {
        let mut s = Settings::default();
        for pos in [Position::Center, Position::Left, Position::Right, Position::LeftSide, Position::RightSide] {
            for shape in [Shape::Island, Shape::Notch] {
                s.island.position = pos;
                s.appearance.shape = shape;
                let c = Cfg::from(&s);
                let max = (600.0, 260.0);
                let surf = c.surface_size(max);
                let b = c.body(surf, max.0, max.1);
                assert!(b.x >= 0.0 && b.y >= 0.0 && b.r() <= surf.0 + 0.01 && b.b() <= surf.1 + 0.01, "{pos:?} {shape:?} {b:?} {surf:?}");
                let a = c.window_area(b, surf);
                assert!(a.contains(b.cx(), b.cy()));
                let (h, _, ears) = c.hit_shape(b, 30.0);
                assert!(h.contains(b.cx(), b.cy()));
                assert_eq!(ears.is_some(), shape == Shape::Notch);
            }
        }
    }

    #[test]
    fn glass_gets_room_for_its_shadow() {
        let mut s = Settings::default();
        s.appearance.surface = crate::settings::Surface::LiquidGlass;
        let (plain, glass) = (Cfg::from(&Settings::default()), Cfg::from(&s));
        assert!(plain.halo == 0.0 && glass.halo > 0.0);
        let max = (600.0, 260.0);
        let surf = glass.surface_size(max);
        let b = glass.body(surf, max.0, max.1);
        let a = glass.window_area(b, surf);
        assert!(a.x <= b.x - glass.halo && a.r() >= b.r() + glass.halo && a.b() >= b.b() + glass.halo, "{a:?} {b:?}");
        assert!(a.r() <= surf.0 + 0.01 && a.b() <= surf.1 + 0.01, "the surface holds the shadow: {a:?} {surf:?}");
        // The click area does not grow with it.
        assert_eq!(glass.hit_shape(b, 30.0), plain.hit_shape(b, 30.0));
        s.runtime.safe_mode = true;
        assert_eq!(Cfg::from(&s).halo, 0.0, "safe mode draws Black");
    }

    #[test]
    fn floating_gap_passes_clicks() {
        let c = Cfg::from(&Settings::default());
        let b = c.body((500.0, 300.0), 400.0, 200.0);
        let (h, r, ears) = c.hit_shape(b, 32.0);
        assert!(ears.is_none() && r > 32.0);
        assert!(!h.contains(b.cx(), b.y - 3.0)); // the 6 DIP gap above the card
        assert!(h.contains(b.cx(), b.y + 1.0));
    }
}
