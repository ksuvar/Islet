//! Bluetooth HUD: "<device> connected" (with its battery level when it reports one) / "disconnected",
//! from `services::bluetooth`.

use super::view::Info;
use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::i18n::t;

pub struct BluetoothHud;

/// (title, detail) for a bluetooth event payload.
pub fn text(v: &serde_json::Value) -> Option<(String, String)> {
    let name = v["name"].as_str().filter(|n| !n.is_empty())?;
    let detail = match (v["connected"].as_bool()?, v["battery"].as_u64()) {
        (true, Some(b)) => format!("{} · {b}%", t("bluetooth.connected")),
        (true, None) => t("bluetooth.connected").to_string(),
        (false, _) => t("bluetooth.disconnected").to_string(),
    };
    Some((name.to_string(), detail))
}

impl Feature for BluetoothHud {
    fn id(&self) -> &'static str {
        "hud.bluetooth"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::Custom("bluetooth", v) = ev
            && ctx.settings().huds.bluetooth
            && let Some((title, detail)) = text(v)
        {
            let on = v["connected"].as_bool() == Some(true);
            let icon = if on { '\u{E702}' } else { '\u{F140}' };
            ctx.island.show_hud("bluetooth", Box::new(Info { icon, tint: None, title, detail }), 2500);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn needs_name_and_state() {
        assert!(super::text(&json!({"name": "", "connected": true})).is_none());
        assert!(super::text(&json!({"name": "Buds"})).is_none());
        let (n, d) = super::text(&json!({"name": "Buds", "connected": true, "battery": 80})).unwrap();
        assert_eq!(n, "Buds");
        assert!(d.ends_with("80%"));
    }
}
