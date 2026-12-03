//! The privacy dot: orange = microphone in use, green = camera in use (wins over the microphone),
//! purple = screen capture / recording. On the resting pill (`island.privacy_dot_pill`) and at the card's
//! top-left, where hovering names the apps. Fed by `services::privacy` (`Event::Custom("privacy")`) and by our
//! own recorder (`Event::Custom("capture.rec_state", bool)`).

use super::PrivacyDot;
use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::controls::Tooltip;
use crate::gfx::{Canvas, Color, Rect};
use crate::i18n::t;
use crate::services::privacy::Usage;

pub const ORANGE: Color = Color::rgb(0xff9f0a);
pub const GREEN: Color = Color::rgb(0x30d158);
pub const PURPLE: Color = Color::rgb(0xbf5af2);

/// Where the dot sits in the card (card-local DIPs, inside the tab bar row); also its hover area.
pub const CARD_DOT: Rect = Rect::new(10.0, 10.0, 24.0, 24.0);

/// The dot colour for what is in use: camera, else microphone, else screen capture.
pub fn color(u: &Usage) -> Option<Color> {
    match () {
        _ if !u.camera.is_empty() => Some(GREEN),
        _ if !u.mic.is_empty() => Some(ORANGE),
        _ if !u.screen.is_empty() => Some(PURPLE),
        _ => None,
    }
}

/// "Camera: Teams · Microphone: Teams, Zoom".
pub fn label(u: &Usage) -> String {
    [(&u.camera, "privacy.camera"), (&u.mic, "privacy.mic"), (&u.screen, "privacy.screen")]
        .iter()
        .filter(|(apps, _)| !apps.is_empty())
        .map(|(apps, key)| format!("{}: {}", t(key), apps.join(", ")))
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn draw_pill(c: &mut Canvas, r: Rect, d: &PrivacyDot, a: f32) {
    if d.pill {
        c.fill_circle(r.r() - 10.0, r.cy(), 3.5, d.color.alpha(a));
    }
}

pub fn draw_card(c: &mut Canvas, d: &PrivacyDot, hover: bool, a: f32) {
    c.fill_circle(CARD_DOT.cx(), CARD_DOT.cy(), 4.0, d.color.alpha(a));
    if hover {
        Tooltip::draw(c, CARD_DOT, &d.label, a);
    }
}

#[derive(Default)]
pub struct Privacy {
    usage: Usage,
    /// Our own recorder's app name while it records.
    own_screen: Option<String>,
    shown: Option<(Color, String, bool)>,
}

impl Privacy {
    fn sync(&mut self, ctx: &mut Ctx) {
        let s = ctx.settings();
        let mut u = self.usage.clone();
        if let Some(a) = &self.own_screen
            && !u.screen.contains(a)
        {
            u.screen.push(a.clone());
        }
        let want = if s.island.sensor_indicator { color(&u).map(|c| (c, label(&u), s.island.privacy_dot_pill)) } else { None };
        if want != self.shown {
            ctx.island.set_privacy_dot(want.clone().map(|(color, label, pill)| PrivacyDot { color, label, pill }));
            self.shown = want;
        }
    }
}

impl Feature for Privacy {
    fn id(&self) -> &'static str {
        "hud.privacy"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom("privacy", v) => {
                self.usage = Usage::from_event(v);
                self.sync(ctx);
            }
            // Our own screen recorder (services::capture).
            Event::Custom("capture.rec_state", v) => {
                self.own_screen = v.as_bool().unwrap_or(false).then(|| t("app.name").to_string());
                self.sync(ctx);
            }
            // The label is translated, so a language change re-sends it too.
            Event::SettingsChanged(p) if crate::settings::touched(p, "island") || crate::settings::touched(p, "general.language") => {
                self.sync(ctx)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_wins_then_mic_then_screen() {
        let mut u = Usage::default();
        assert_eq!(color(&u), None);
        u.screen.push("Rec".into());
        assert_eq!(color(&u), Some(PURPLE));
        u.mic.push("Zoom".into());
        assert_eq!(color(&u), Some(ORANGE));
        u.camera.push("Zoom".into());
        assert_eq!(color(&u), Some(GREEN));
        assert_eq!(label(&u).matches(": ").count(), 3);
    }
}
