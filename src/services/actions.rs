//! Actions on the bus that no other feature owns, plus the tray menu's own items:
//! next audio output, power mode cycle, stream chat / camera mirror tabs, tray toggles
//! (`Action::Ipc("tray.toggle", "<bool setting path>")`), Connect OBS, and the first-run welcome + tour
//! (`tray.welcome`, `tray.tour`; shown once, remembered in `keys.welcome_shown`).

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::i18n::t;
use serde_json::Value;

fn notice(ctx: &mut Ctx, id: &str, icon: char, title: &str, body: String, ms: u32) {
    ctx.island.push_notice(Notice { id: id.into(), icon, title: title.into(), body, ms, tab: None });
}

/// The toggle-card shortcut, when one is set and registered (never in safe mode).
fn card_key(ctx: &Ctx) -> Option<String> {
    let k = ctx.settings().keys.toggle_card.trim();
    (!k.is_empty() && !ctx.settings().runtime.safe_mode).then(|| k.to_string())
}

fn welcome(ctx: &mut Ctx) {
    let body = match card_key(ctx) {
        Some(k) => t("welcome.body").replace("{key}", &k),
        None => t("welcome.body_no_key").into(),
    };
    notice(ctx, "tour.welcome", '\u{E789}', t("welcome.title"), body, 8000);
}

fn tour(ctx: &mut Ctx) {
    let key = card_key(ctx);
    let steps = [
        ("tour.1", '\u{E8B0}', "tour.1.title", "tour.1.body"),
        ("tour.2", '\u{E8A9}', "tour.2.title", "tour.2.body"),
        ("tour.3", '\u{E765}', "tour.3.title", "tour.3.body"),
        ("tour.4", '\u{E713}', "tour.4.title", "tour.4.body"),
    ];
    // Distinct ids queue one after another on the island.
    for (id, icon, title, body) in steps {
        let body = t(body);
        // The shortcut step only makes sense with a shortcut.
        let Some(body) = (match &key {
            Some(k) => Some(body.replace("{key}", k)),
            None => (!body.contains("{key}")).then(|| body.to_string()),
        }) else {
            continue;
        };
        notice(ctx, id, icon, t(title), body, 6000);
    }
}

fn toggle(ctx: &mut Ctx, path: &str) {
    let Some(Value::Bool(on)) = ctx.settings().get_path(path) else {
        crate::log_warn!("tray: {path} is not a switch");
        return;
    };
    if let Err(e) = ctx.set_setting(path, Value::Bool(!on)) {
        crate::log_warn!("tray: {e}");
    }
}

#[derive(Default)]
pub struct Actions;

impl Feature for Actions {
    fn id(&self) -> &'static str {
        "actions"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        if !ctx.settings().keys.welcome_shown && !ctx.settings().runtime.safe_mode {
            welcome(ctx);
            tour(ctx);
            ctx.update_settings("keys.welcome_shown", |s| s.keys.welcome_shown = true);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        let Event::Action(a) = ev else { return };
        match a {
            Action::NextAudioOutput => match crate::services::audio_out::next() {
                Ok(crate::services::audio_out::Switched::To(name)) => notice(ctx, "actions.audio", '\u{E7F5}', t("notice.audio_output"), name, 2500),
                Ok(crate::services::audio_out::Switched::Only) => notice(ctx, "actions.audio", '\u{E7F5}', t("notice.audio_output_only"), String::new(), 2500),
                Ok(crate::services::audio_out::Switched::OpenedSettings) => {}
                Err(e) => {
                    crate::log_warn!("audio output: {e}");
                    notice(ctx, "actions.audio", '\u{E7F5}', t("notice.audio_output_failed"), String::new(), 3000);
                }
            },
            Action::PowerMode => match crate::services::power_mode::cycle() {
                Ok(name) => notice(ctx, "actions.power", '\u{E945}', t("notice.power_mode"), name.into(), 2500),
                Err(e) => {
                    crate::log_warn!("power mode: {e}");
                    notice(ctx, "actions.power", '\u{E945}', t("notice.power_mode_failed"), String::new(), 3000);
                }
            },
            Action::Ipc(name, arg) => match name.as_str() {
                "calls.mirror" => ctx.island.open_tab("camera"),
                "tray.toggle" => toggle(ctx, arg.as_str().unwrap_or_default()),
                "tray.connect_obs" => {
                    let _ = ctx.set_setting("streaming.obs", Value::Bool(true));
                    ctx.emit(Event::Action(Action::OpenSettings));
                }
                "tray.welcome" => welcome(ctx),
                "tray.tour" => tour(ctx),
                _ => {}
            },
            _ => {}
        }
    }
}
