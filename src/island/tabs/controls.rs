//! Controls tab: toggle tiles (Wi-Fi, Bluetooth, night light, focus, mute, power mode) and the brightness /
//! volume sliders. System state comes from `services::controls` (`Event::Custom(STATE)`), loaded when the
//! tab shows and released when it hides; volume and mute come from `services::audio` (`Event::Volume`).
//! A plain click always acts in place. A switch the system does not offer shows why in its tooltip; only a
//! right click or a long press opens the tile's Windows Settings page.

use super::{Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::controls::{Change, Slider, Tooltip};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::services::audio;
use crate::services::controls::{self as svc, Cmd, State};
use crate::settings::Settings;

const W: f32 = 520.0;
const H: f32 = 172.0;
const TILES: usize = 6;
const TILE: (f32, f32) = (74.0, 66.0);
const GAP: f32 = 8.0;
/// Holding a tile this long opens its Windows Settings page on release.
const LONG_PRESS: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tile {
    Wifi,
    Bluetooth,
    NightLight,
    Focus,
    Mute,
    Power,
}

const ORDER: [Tile; TILES] = [Tile::Wifi, Tile::Bluetooth, Tile::NightLight, Tile::Focus, Tile::Mute, Tile::Power];

pub struct Controls {
    st: State,
    /// A state arrived since the tab was shown (until then tiles do nothing).
    loaded: bool,
    muted: bool,
    bright: Slider,
    volume: Slider,
    hover: Option<usize>,
    press: Option<(usize, std::time::Instant)>,
    r: Rect,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            st: State::default(),
            loaded: false,
            muted: false,
            bright: Slider::new(t("ctl.brightness"), 0.5),
            volume: Slider::new(t("ctl.volume"), 0.0),
            hover: None,
            press: None,
            r: Rect::new(0.0, 0.0, W, H),
        }
    }
}

impl Controls {
    fn tile_rect(&self, i: usize) -> Rect {
        let x0 = self.r.x + (W - (TILES as f32 * TILE.0 + (TILES - 1) as f32 * GAP)) / 2.0;
        Rect::new(x0 + i as f32 * (TILE.0 + GAP), self.r.y + 6.0, TILE.0, TILE.1)
    }

    /// Glyph, label, on (None = not available here).
    fn look(&self, tile: Tile) -> (char, String, Option<bool>) {
        let st = &self.st;
        match tile {
            Tile::Wifi => ('\u{E701}', t("ctl.wifi").into(), st.wifi),
            Tile::Bluetooth => ('\u{E702}', t("ctl.bluetooth").into(), st.bluetooth),
            Tile::NightLight => ('\u{E708}', t("ctl.night_light").into(), st.night_light),
            Tile::Focus => ('\u{E7ED}', t("ctl.focus").into(), st.focus),
            Tile::Mute => (if self.muted { '\u{E74F}' } else { '\u{E767}' }, t("ctl.mute").into(), Some(self.muted)),
            Tile::Power => {
                let label: String = match st.power {
                    _ if st.plan.is_some() => st.plan.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| t("ctl.power").into()),
                    Some(0) => t("ctl.power_saver").into(),
                    Some(2) => t("ctl.power_best").into(),
                    Some(_) => t("ctl.power_balanced").into(),
                    None => t("ctl.power").into(),
                };
                ('\u{E945}', label.into(), st.power.map(|_| false))
            }
        }
    }

    /// i18n key saying why the tile is unavailable.
    fn why(&self, tile: Tile) -> Option<&str> {
        let w = &self.st.why;
        match tile {
            Tile::Wifi => w.wifi.as_deref(),
            Tile::Bluetooth => w.bluetooth.as_deref(),
            Tile::NightLight => w.night_light.as_deref(),
            Tile::Focus => w.focus.as_deref(),
            Tile::Mute => None,
            Tile::Power => w.power.as_deref(),
        }
    }

    /// Acts in place; an unavailable tile does nothing (its tooltip says why).
    fn click(&mut self, tile: Tile) {
        let st = &mut self.st;
        match tile {
            Tile::Wifi => {
                if let Some(on) = st.wifi {
                    (st.wifi, _) = (Some(!on), svc::send(Cmd::Wifi(!on)));
                }
            }
            Tile::Bluetooth => {
                if let Some(on) = st.bluetooth {
                    (st.bluetooth, _) = (Some(!on), svc::send(Cmd::Bluetooth(!on)));
                }
            }
            Tile::NightLight => {
                if let Some(on) = st.night_light {
                    (st.night_light, _) = (Some(!on), svc::send(Cmd::NightLight(!on)));
                }
            }
            Tile::Focus => {
                if let Some(on) = st.focus {
                    (st.focus, _) = (Some(!on), svc::send(Cmd::Focus(!on)));
                }
            }
            Tile::Mute => {
                self.muted = !self.muted;
                svc::send(Cmd::Mute(self.muted));
            }
            Tile::Power => {
                if let (Some(p), None) = (st.power, &st.plan) {
                    (st.power, _) = (Some((p + 1) % svc::power::MODES.len()), svc::send(Cmd::PowerNext));
                }
            }
        }
    }

    /// The tile's Windows Settings page (right click or long press only).
    fn open_settings(&self, ctx: &mut Ctx, tile: Tile) {
        crate::shell::open_path(std::path::Path::new(settings_uri(tile)));
        ctx.island.close();
    }

    fn tile_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..TILES).find(|&i| self.tile_rect(i).contains(x, y))
    }

    fn slider_rows(&self) -> (Rect, Rect) {
        let y = self.r.y + TILE.1 + 22.0;
        (Rect::new(self.r.x + 20.0, y, W - 40.0, 32.0), Rect::new(self.r.x + 20.0, y + 40.0, W - 40.0, 32.0))
    }
}

fn settings_uri(tile: Tile) -> &'static str {
    match tile {
        Tile::Wifi => "ms-settings:network-wifi",
        Tile::Bluetooth => "ms-settings:bluetooth",
        Tile::NightLight => "ms-settings:nightlight",
        // Do not disturb lives on the notifications page on Windows 11 (the old quiet hours URI redirects there).
        Tile::Focus => "ms-settings:notifications",
        Tile::Mute => "ms-settings:sound",
        Tile::Power => "ms-settings:powersleep",
    }
}

/// Every reason key the service sends (`services::controls::Why`).
const WHY: [&str; 8] =
    ["ctl.why.no_wifi", "ctl.why.wifi_switch", "ctl.why.no_bluetooth", "ctl.why.radio_denied", "ctl.why.night_light", "ctl.why.focus", "ctl.why.power", "ctl.why.plan"];

fn why_text(key: &str) -> &'static str {
    WHY.iter().find(|k| **k == key).map_or("", |k| t(k))
}

/// What a released press does: a long press opens Settings, a short one toggles.
fn is_long_press(held: std::time::Duration) -> bool {
    held >= LONG_PRESS
}

impl Tab for Controls {
    fn id(&self) -> &'static str {
        "controls"
    }
    fn icon(&self) -> char {
        '\u{E9E9}'
    }
    fn title(&self) -> &'static str {
        "tab.controls"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.controls_tab
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom(svc::STATE, v) => {
                if let Ok(st) = serde_json::from_value::<State>(v.clone()) {
                    if let Some(b) = st.brightness
                        && !self.bright.dragging()
                    {
                        self.bright.value = b;
                    }
                    self.st = st;
                    self.loaded = true;
                    ctx.request_frame();
                }
            }
            Event::Volume { level, muted, .. } => {
                if !self.volume.dragging() {
                    self.volume.value = *level;
                }
                self.muted = *muted;
                ctx.request_frame();
            }
            _ => {}
        }
    }

    fn shown(&mut self, _ctx: &mut Ctx, visible: bool) {
        if visible {
            (self.bright.name, self.volume.name) = (t("ctl.brightness").into(), t("ctl.volume").into());
            svc::send(Cmd::Refresh);
        } else {
            svc::send(Cmd::Release);
            (self.loaded, self.hover, self.press) = (false, None, None);
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let p = c.pal;
        let accent = if p.accent == Color::WHITE { p.fg } else { p.accent };
        let ink = if 0.299 * accent.r + 0.587 * accent.g + 0.114 * accent.b > 0.6 { Color::rgb(0x111111) } else { Color::WHITE };
        for (i, tile) in ORDER.into_iter().enumerate() {
            let tr = self.tile_rect(i);
            let (glyph, label, on) = self.look(tile);
            let hover = self.hover == Some(i);
            let (fg, sub) = match on {
                Some(true) => {
                    c.fill_rrect(tr, 6.0, accent.alpha(a * if hover { 0.85 } else { 1.0 }));
                    (ink, ink)
                }
                _ => {
                    if p.oled {
                        c.stroke_rrect(tr.inset(0.5, 0.5), 6.0, if hover { p.fg3 } else { p.hairline }.alpha(a), 1.0);
                    } else {
                        c.fill_rrect(tr, 6.0, p.control.alpha(a * if hover { 1.6 } else { 1.0 }));
                        c.stroke_rrect(tr.inset(0.5, 0.5), 6.0, p.hairline.alpha(a), 1.0);
                    }
                    if on.is_none() && self.loaded { (p.fg3, p.fg3) } else { (p.fg, p.fg2) }
                }
            };
            c.icon(glyph, Rect::new(tr.x, tr.y + 8.0, tr.w, 28.0), 17.0, fg.alpha(a));
            c.text(&label, Rect::new(tr.x + 4.0, tr.y + 40.0, tr.w - 8.0, 18.0), Font::ui(11.5).center(), sub.alpha(a));
        }
        let (br, vr) = self.slider_rows();
        c.icon('\u{E706}', Rect::new(br.x, br.y, 24.0, br.h), 15.0, p.fg2.alpha(a));
        if self.st.brightness.is_some() {
            self.bright.draw(c, Rect::new(br.x + 40.0, br.y, br.w - 52.0, br.h), a);
        } else {
            let msg = if self.loaded { t("ctl.no_brightness") } else { "" };
            c.text(msg, Rect::new(br.x + 40.0, br.y, br.w - 52.0, br.h), Font::ui(12.5), p.fg3.alpha(a));
        }
        let vg = crate::huds::volume::glyph(self.volume.value, self.muted);
        c.icon(vg, Rect::new(vr.x, vr.y, 24.0, vr.h), 15.0, p.fg2.alpha(a));
        self.volume.draw(c, Rect::new(vr.x + 40.0, vr.y, vr.w - 52.0, vr.h), a);
        if let Some(i) = self.hover.filter(|_| self.loaded && self.press.is_none()) {
            let tip = self.why(ORDER[i]).map_or(t("ctl.hint"), why_text);
            Tooltip::draw(c, self.tile_rect(i), tip, a);
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        if self.st.brightness.is_some() {
            let ch = self.bright.pointer(p);
            if let Change::Value(v) | Change::Commit(v) = ch {
                svc::set_brightness(v);
            }
            redraw |= ch.redraw();
        }
        let ch = self.volume.pointer(p);
        if let Change::Value(v) | Change::Commit(v) = ch {
            audio::send(audio::Cmd::Set(v));
        }
        redraw |= ch.redraw();
        if self.bright.dragging() || self.volume.dragging() {
            return redraw;
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.tile_at(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        match p.kind {
            PointerKind::Down => {
                self.press = hit.map(|i| (i, std::time::Instant::now()));
                redraw = true; // hides the tooltip while pressed
            }
            PointerKind::Up => {
                if let Some(i) = hit
                    && let Some((pi, at)) = self.press
                    && pi == i
                    && self.loaded
                {
                    if is_long_press(at.elapsed()) {
                        self.open_settings(ctx, ORDER[i]);
                    } else {
                        self.click(ORDER[i]);
                    }
                }
                self.press = None;
                redraw = true;
            }
            PointerKind::Leave => self.press = None,
            PointerKind::Move => {}
        }
        redraw
    }

    fn context(&mut self, ctx: &mut Ctx, x: f32, y: f32) -> bool {
        let Some(i) = self.tile_at(x, y) else { return false };
        self.open_settings(ctx, ORDER[i]);
        true
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        // Over the brightness row the wheel steps brightness; elsewhere the island turns the volume.
        if self.st.brightness.is_some() && self.bright.hovered() {
            if let Change::Value(v) | Change::Commit(v) = self.bright.wheel(d) {
                svc::set_brightness(v);
            }
            ctx.request_frame();
            return true;
        }
        false
    }

    fn animating(&self) -> bool {
        self.bright.animating() || self.volume.animating()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn plain_click_never_opens_settings() {
        assert!(!is_long_press(Duration::from_millis(120)));
        assert!(!is_long_press(Duration::from_millis(499)));
        assert!(is_long_press(Duration::from_millis(500)));
    }

    #[test]
    fn unavailable_tiles_do_nothing_on_click() {
        let mut c = Controls { loaded: true, ..Default::default() };
        c.st.plan = Some("Ultimate".into());
        c.st.power = Some(1);
        for tile in [Tile::Wifi, Tile::Bluetooth, Tile::NightLight, Tile::Focus, Tile::Power] {
            c.click(tile);
        }
        assert_eq!((c.st.wifi, c.st.bluetooth, c.st.night_light, c.st.focus, c.st.power), (None, None, None, None, Some(1)));
        for tile in ORDER {
            assert!(settings_uri(tile).starts_with("ms-settings:"));
        }
        for k in WHY {
            assert_ne!(why_text(k), k, "{k} has a string");
        }
        assert_eq!(why_text("nope"), "");
    }
}
