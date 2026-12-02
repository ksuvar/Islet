//! Global hotkeys: every `keys.*` setting is registered with `RegisterHotKey` on the message window (no
//! keyboard hooks, see the anti-cheat rules) and turned into `Event::Action` when pressed. That event is the
//! action bus: the feature that owns an action handles it in `on_event` (media, island, capture, OBS,
//! reminders, focus timer, mic, `services::actions` for the rest), whether it came from a key, the tray or
//! the settings window.
//!
//! A combination another app already owns is skipped (RegisterHotKey fails) and named in one notice; the
//! same combination given to two of our actions keeps the first. Off in safe mode. Nothing runs between
//! presses (the system delivers WM_HOTKEY), so idle stays idle.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::settings::Keys;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

/// Our RegisterHotKey ids: BASE + index into `bindings()` (other features use their own ranges).
const BASE: i32 = 0x4B00;

/// "Ctrl+Alt+Shift+Win+<key>" -> (modifiers incl. MOD_NOREPEAT, virtual key). Keys: A-Z, 0-9, F1-F24,
/// Space, Enter, Tab, Esc, Backspace, Insert, Delete, Home, End, PageUp, PageDown, arrows, Num0-Num9,
/// NumAdd/NumSubtract/NumMultiply/NumDivide/NumDecimal, MediaPlayPause/MediaNext/MediaPrev, Pause,
/// PrintScreen and `-=[];',./\``. The names match the settings recorder (`controls.js` KEYNAMES).
/// A modifier is required except for F-keys, media keys, Pause and PrintScreen (same rule as `combo()`).
pub fn parse(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let (mut mods, mut vk) = (MOD_NOREPEAT, None);
    for part in s.split('+').map(str::trim) {
        let k = part.to_ascii_lowercase();
        match k.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            _ if vk.is_some() => return None,
            _ => vk = Some(key(&k)?),
        }
    }
    let vk = vk?;
    let alone = (0x70..=0x87).contains(&vk) || (0xB0..=0xB3).contains(&vk) || vk == 0x13 || vk == 0x2C;
    (mods != MOD_NOREPEAT || alone).then_some((mods, vk))
}

fn key(k: &str) -> Option<u32> {
    let b = k.as_bytes();
    Some(match k {
        _ if b.len() == 1 && b[0].is_ascii_alphanumeric() => b[0].to_ascii_uppercase() as u32,
        _ if b.len() > 1 && b[0] == b'f' => match k[1..].parse::<u32>() {
            Ok(n @ 1..=24) => 0x6F + n,
            _ => return None,
        },
        _ if k.starts_with("num") && k.len() == 4 && b[3].is_ascii_digit() => 0x60 + (b[3] - b'0') as u32,
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "backspace" => 0x08,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "numadd" => 0x6B,
        "numsubtract" => 0x6D,
        "nummultiply" => 0x6A,
        "numdivide" => 0x6F,
        "numdecimal" => 0x6E,
        "medianext" => 0xB0,
        "mediaprev" => 0xB1,
        "mediaplaypause" => 0xB3,
        "pause" => 0x13,
        "printscreen" | "prtsc" => 0x2C,
        ";" => 0xBA,
        "=" => 0xBB,
        "," => 0xBC,
        "-" => 0xBD,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        "[" => 0xDB,
        "\\" => 0xDC,
        "]" => 0xDD,
        "'" => 0xDE,
        _ => return None,
    })
}

/// Every hotkey setting and the action it sends, in registration order (earlier wins a duplicate).
fn bindings(k: &Keys) -> Vec<(&str, Action)> {
    let mut v = vec![
        (k.toggle_card.as_str(), Action::ToggleCard),
        (&k.play_pause, Action::PlayPause),
        (&k.timer, Action::TimerToggle),
        (&k.hide, Action::ToggleHidden),
        (&k.mic_mute, Action::MicMute),
        (&k.obs_record, Action::ObsRecord),
        (&k.obs_stream, Action::ObsStream),
        (&k.next_audio_output, Action::NextAudioOutput),
        (&k.power_mode, Action::PowerMode),
        (&k.colour_pick, Action::ColorPick),
        (&k.screenshot, Action::Screenshot),
        (&k.screen_record, Action::ScreenRecord),
        (&k.new_reminder, Action::NewReminder),
        (&k.stream_chat, Action::StreamChat),
        (&k.mirror, Action::Ipc("calls.mirror".into(), serde_json::Value::Null)),
    ];
    v.extend(k.launcher.iter().take(6).enumerate().map(|(i, s)| (s.as_str(), Action::Launcher(i as u8 + 1))));
    v
}

#[derive(Default)]
pub struct Hotkeys {
    /// Registered (id, action).
    live: Vec<(i32, Action)>,
    /// Combinations other apps own, as last reported (one notice per change, not per settings save).
    taken: Vec<String>,
}

impl Hotkeys {
    fn unregister(&mut self, ctx: &Ctx) {
        for (id, _) in self.live.drain(..) {
            unsafe {
                let _ = UnregisterHotKey(Some(ctx.hwnd), id);
            }
        }
    }

    fn sync(&mut self, ctx: &mut Ctx) {
        self.unregister(ctx);
        if ctx.settings().runtime.safe_mode {
            return;
        }
        let mut used: Vec<(HOT_KEY_MODIFIERS, u32)> = Vec::new();
        let mut taken = Vec::new();
        for (i, (combo, action)) in bindings(&ctx.settings().keys).into_iter().enumerate() {
            if combo.trim().is_empty() {
                continue;
            }
            let Some(k) = parse(combo) else {
                crate::log_warn!("hotkeys: cannot read \"{combo}\"");
                continue;
            };
            if used.contains(&k) {
                crate::log_info!("hotkeys: {combo} is set twice; the first action keeps it");
                continue;
            }
            used.push(k);
            let id = BASE + i as i32;
            match unsafe { RegisterHotKey(Some(ctx.hwnd), id, k.0, k.1) } {
                Ok(()) => self.live.push((id, action)),
                Err(e) => {
                    crate::log_info!("hotkeys: {combo} is taken ({e})");
                    taken.push(combo.to_string());
                }
            }
        }
        if !taken.is_empty() && taken != self.taken {
            ctx.island.push_notice(Notice {
                id: "hotkeys.taken".into(),
                icon: '\u{E765}',
                title: crate::i18n::t("notice.hotkeys_taken").into(),
                body: crate::i18n::t("notice.hotkeys_taken_body").replace("{keys}", &taken.join(", ")),
                ms: 6000,
                tab: None,
            });
        }
        self.taken = taken;
    }
}

impl Feature for Hotkeys {
    fn id(&self) -> &'static str {
        "hotkeys"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "keys") => self.sync(ctx),
            &Event::WinMsg { msg: WM_HOTKEY, wparam, .. } => {
                if let Some((_, a)) = self.live.iter().find(|(id, _)| *id as usize == wparam) {
                    ctx.emit(Event::Action(a.clone()));
                }
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        self.unregister(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combinations() {
        assert_eq!(parse("Ctrl+Alt+N"), Some((MOD_NOREPEAT | MOD_CONTROL | MOD_ALT, 'N' as u32)));
        assert_eq!(parse(" ctrl + shift + 5 "), Some((MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT, '5' as u32)));
        assert_eq!(parse("Win+F12"), Some((MOD_NOREPEAT | MOD_WIN, 0x7B)));
        assert_eq!(parse("F13"), Some((MOD_NOREPEAT, 0x7C)), "F-keys work alone");
        assert_eq!(parse("Ctrl+Alt+Shift+R").map(|k| k.1), Some('R' as u32));
        assert_eq!(parse("Alt+Num7").map(|k| k.1), Some(0x67));
        assert_eq!(parse("Ctrl+PageDown").map(|k| k.1), Some(0x22));
        assert_eq!(parse("Ctrl+/").map(|k| k.1), Some(0xBF));
        assert_eq!(parse("Ctrl+NumAdd").map(|k| k.1), Some(0x6B));
        assert_eq!(parse("Alt+NumDecimal").map(|k| k.1), Some(0x6E));
        assert_eq!(parse("MediaPlayPause"), Some((MOD_NOREPEAT, 0xB3)), "media keys work alone");
        assert_eq!(parse("MediaPrev").map(|k| k.1), Some(0xB1));
        assert_eq!(parse("PrintScreen"), Some((MOD_NOREPEAT, 0x2C)));
        assert_eq!(parse("Pause"), Some((MOD_NOREPEAT, 0x13)));
        assert_eq!(parse("NumAdd"), None, "numpad keys still need a modifier");
        assert_eq!(parse("N"), None, "a plain letter would eat typing");
        assert_eq!(parse("Ctrl+Alt"), None);
        assert_eq!(parse("Ctrl+A+B"), None);
        assert_eq!(parse("Ctrl+F25"), None);
        assert_eq!(parse("Ctrl+Nope"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn every_key_setting_has_an_action_and_defaults_do_not_clash() {
        let k = Keys::default();
        let b = bindings(&k);
        assert_eq!(b.len(), 15 + 6);
        assert!(b.iter().any(|(_, a)| *a == Action::Launcher(6)));
        let parsed: Vec<_> = b.iter().filter(|(c, _)| !c.is_empty()).map(|(c, _)| parse(c).unwrap_or_else(|| panic!("default {c}"))).collect();
        for (i, x) in parsed.iter().enumerate() {
            assert!(!parsed[..i].contains(x), "two defaults share a key");
        }
    }
}
