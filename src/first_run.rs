//! Choices made in the installer, applied once through the normal settings path:
//! `islet.exe --first-run taskbar=1 glass=1` (also when forwarded to a running instance), or the same tokens
//! in `%APPDATA%\Islet\first-run.txt` when setup closed without starting Islet (applied at the next start and
//! removed once settings.json has them). The setup only ever passes ticked boxes, so these never turn anything off.

use crate::app::{Ctx, Feature};
use crate::event::Event;
use serde_json::{Value, json};
use std::path::Path;

pub const ARG: &str = "--first-run";
/// Written by setup (setup/src/install.rs `save_first_run`) next to settings.json.
const FILE: &str = "first-run.txt";

/// The setting changes asked for by the tokens after `--first-run` (up to the next `--` option).
pub fn changes(args: &[String]) -> Vec<(&'static str, Value)> {
    let Some(i) = args.iter().position(|a| a == ARG) else { return Vec::new() };
    let mut out = Vec::new();
    for a in args[i + 1..].iter().take_while(|a| !a.starts_with("--")) {
        match a.to_ascii_lowercase().as_str() {
            "taskbar=1" => {
                out.push(("taskbar.enabled", json!(true)));
                out.push(("taskbar.hide_windows_taskbar", json!(true)));
            }
            "glass=1" => out.push(("appearance.surface", json!("liquid_glass"))),
            _ => {}
        }
    }
    out
}

/// The pending file as argv.
fn read_pending(path: &Path) -> Option<Vec<String>> {
    let s = std::fs::read_to_string(path).ok()?;
    Some(std::iter::once(ARG.to_string()).chain(s.split_whitespace().map(String::from)).collect())
}

fn apply(ctx: &mut Ctx, args: &[String]) {
    for (path, v) in changes(args) {
        match ctx.set_setting(path, v) {
            Ok(()) => crate::log_info!("first run: {path} on"),
            Err(e) => crate::log_warn!("first run: {path}: {e}"),
        }
    }
}

pub struct FirstRun;

impl Feature for FirstRun {
    fn id(&self) -> &'static str {
        "first_run"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        let file = crate::log::data_dir().join(FILE);
        if let Some(args) = read_pending(&file) {
            apply(ctx, &args);
            // Saved now, not by the debounce: a crash during startup must not lose the choices. The file goes
            // only once they are on disk (applying it twice is harmless: the tokens only turn things on).
            match crate::settings::save(ctx.settings()) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&file);
                }
                Err(e) => crate::log_warn!("first run: settings not saved, keeping {FILE}: {e}"),
            }
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::Argv(args) = ev {
            apply(ctx, args);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Settings, Surface};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn flags() {
        assert!(changes(&s(&[])).is_empty());
        assert!(changes(&s(&["taskbar=1"])).is_empty(), "only after --first-run");
        assert!(changes(&s(&["--first-run"])).is_empty());
        assert!(changes(&s(&["--first-run", "taskbar=0", "glass=0", "bogus"])).is_empty());
        let c = changes(&s(&["--first-run", "TASKBAR=1", "glass=1"]));
        let paths: Vec<_> = c.iter().map(|(p, _)| *p).collect();
        assert_eq!(paths, ["taskbar.enabled", "taskbar.hide_windows_taskbar", "appearance.surface"]);
        // Tokens stop at the next option.
        assert_eq!(changes(&s(&["--first-run", "--settings", "glass=1"])).len(), 0);
        assert_eq!(changes(&s(&["--safe", "--first-run", "glass=1"])).len(), 1);
    }

    #[test]
    fn applies_through_the_schema() {
        let mut st = Settings::default();
        st.taskbar.hide_windows_taskbar = false;
        for (p, v) in changes(&s(&["--first-run", "taskbar=1", "glass=1"])) {
            st.set_path(p, v).unwrap();
        }
        assert!(st.taskbar.enabled && st.taskbar.hide_windows_taskbar);
        assert_eq!(st.appearance.surface, Surface::LiquidGlass);
    }

    #[test]
    fn pending_file_reads_as_argv() {
        let dir = std::env::temp_dir().join(format!("islet-first-run-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(FILE);
        assert_eq!(read_pending(&f), None);
        std::fs::write(&f, "taskbar=1 glass=1\r\n").unwrap();
        let args = read_pending(&f).unwrap();
        assert_eq!(args, s(&["--first-run", "taskbar=1", "glass=1"]));
        assert_eq!(changes(&args).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
