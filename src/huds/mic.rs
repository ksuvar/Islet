//! Global microphone mute: `Action::MicMute` (the `keys.mic_mute` hotkey bound by `services::hotkeys`, the tray,
//! the Calls tab) toggles the default capture endpoints through `services::mic`.
//! The mic HUD (`calls.mic_hud`) shows every mute change, whoever made it (Windows, a headset button, a call app).

use super::battery::RED;
use super::view::Info;
use crate::app::{Ctx, Feature};
use crate::event::{Action, Event};
use crate::i18n::t;
use crate::services::mic;

#[derive(Default)]
pub struct MicHud {
    muted: Option<bool>,
}

impl Feature for MicHud {
    fn id(&self) -> &'static str {
        "hud.mic"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Action(Action::MicMute) => mic::send(mic::Cmd::Toggle),
            Event::Action(Action::Ipc(name, v)) if name == "mic.mute" => {
                if let Some(m) = v.as_bool() {
                    mic::send(mic::Cmd::Set(m));
                }
            }
            Event::Custom("mic", v) => {
                let (muted, initial) = mic::parse(v);
                let changed = self.muted.replace(muted).is_some_and(|m| m != muted);
                if changed && !initial && ctx.settings().calls.mic_hud && !ctx.island.is_open() {
                    let (icon, title, tint) =
                        if muted { ('\u{EC54}', t("mic.muted"), Some(RED)) } else { ('\u{E720}', t("mic.unmuted"), None) };
                    ctx.island.show_hud("mic", Box::new(Info { icon, tint, title: title.into(), detail: String::new() }), 1500);
                }
            }
            _ => {}
        }
    }
}
