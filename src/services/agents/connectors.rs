//! Connect / Disconnect for each agent: add ONLY our entries to the agent's own config, remove exactly those.
//!
//! Rules: the file is copied to `<file>.islet-backup` before every change; Connect is idempotent (our old
//! entries are removed and re-added, an unchanged file is not rewritten); Disconnect removes only entries
//! that point at our endpoint (`127.0.0.1:<port>/agent?source=`), or our marked text block / own file.
//! A file we cannot parse is never touched. An agent whose config folder does not exist is "not installed".
//!
//! Every hook only reports to `http://127.0.0.1:<tools.port>/agent?source=<id>&event=<name>`; command
//! hooks pipe the agent's JSON into `curl.exe` (in Windows since 1803), HTTP hooks post it directly.
//!
//! | id          | file (under the home folder)                 | how                                     |
//! |-------------|----------------------------------------------|-----------------------------------------|
//! | claude      | .claude/settings.json                        | HTTP hooks (SessionStart: command)      |
//! | claude_limits | .claude/settings.json                      | `statusLine` command (plan limits, `usage.rs`); refused when one is set or `disableAllHooks` is on |
//! | codex       | .codex/hooks.json + .codex/config.toml       | command hooks + top-level `notify`      |
//! | gemini      | .gemini/settings.json + .gemini/config/hooks.json | Gemini CLI hooks + Antigravity hook set "islet" |
//! | t3          | the claude + codex entries (T3 Code runs them; sessions are recognised by the process chain) |
//! | hermes      | .hermes/config.yaml                          | marked `hooks:` block                   |
//! | cursor      | .cursor/hooks.json                           | command hooks (non-blocking events)     |
//! | opencode    | .config/opencode/plugins/islet.js            | own plugin file                         |
//! | aider       | .aider.conf.yml                              | marked notifications-command block      |
//! | copilot     | .copilot/hooks/islet.json                    | own hooks file                          |
//! | qwen        | .qwen/settings.json                          | command hooks                           |

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const BEGIN: &str = "# islet:begin (added by Islet; Disconnect in Islet removes this block)";
const END: &str = "# islet:end";
const TOML_MARK: &str = "# islet";

/// Connector ids (the settings page's `agents.connect` args) and their display names.
pub const CONNECTORS: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("gemini", "Gemini CLI / Antigravity"),
    ("t3", "T3 Code"),
    ("hermes", "Hermes"),
    ("cursor", "Cursor CLI"),
    ("opencode", "OpenCode"),
    ("aider", "Aider"),
    ("copilot", "GitHub Copilot CLI"),
    ("qwen", "Qwen Code"),
    ("claude_limits", "Claude Code plan limits"),
];

pub fn url(port: u16, source: &str, event: &str) -> String {
    format!("http://127.0.0.1:{port}/agent?source={source}&event={event}")
}

/// Shell line that posts the hook's stdin (bash, cmd and PowerShell all accept this quoting).
fn curl(port: u16, source: &str, event: &str) -> String {
    format!("curl.exe -s -m 3 -H \"Content-Type: application/json\" --data-binary \"@-\" \"{}\"", url(port, source, event))
}

/// Claude Code's config folder: `CLAUDE_CONFIG_DIR` when set (only for the real home, so tests stay in theirs).
fn claude_dir(home: &Path) -> PathBuf {
    let env = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty() && self::home().as_deref() == Some(home));
    env.map(PathBuf::from).unwrap_or_else(|| home.join(".claude"))
}

/// Ours = points at our agent endpoint.
fn ours(v: &Value) -> bool {
    let s = v.to_string();
    s.contains("127.0.0.1:") && s.contains("/agent?source=")
}

/// How one file is changed.
enum Kind {
    /// `{"hooks": {Event: [{"matcher"?, "hooks": [handler]}]}}` (Claude, Codex, Gemini, Qwen).
    Groups(Vec<(&'static str, Value)>),
    /// `{"version": 1, "hooks": {event: [handler]}}` (Cursor).
    Flat(Vec<(&'static str, Value)>),
    /// A top-level key holding a whole hook set (Antigravity).
    Named(&'static str, Value),
    /// A file that is entirely ours.
    Own(String),
    /// A marked block appended to a YAML file; refused when one of these top-level keys already exists.
    Block(String, &'static [&'static str]),
    /// A top-level TOML line (`notify = [...]`), skipped when the key is already set.
    TomlLine(&'static str, String),
}

struct Edit {
    /// Must exist (the agent is installed).
    dir: PathBuf,
    path: PathBuf,
    kind: Kind,
}

fn groups(port: u16, source: &str, events: &[&'static str], handler: impl Fn(String) -> Value) -> Kind {
    Kind::Groups(events.iter().map(|e| (*e, json!({ "hooks": [handler(curl(port, source, e))] }))).collect())
}

fn claude(home: &Path, port: u16) -> Edit {
    let events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Notification", "Stop", "SubagentStop", "SessionEnd"];
    let list = events
        .iter()
        .map(|e| {
            // SessionStart runs command hooks only.
            let h = if *e == "SessionStart" {
                json!({ "type": "command", "command": curl(port, "claude", e), "timeout": 5 })
            } else {
                json!({ "type": "http", "url": url(port, "claude", e), "timeout": 3 })
            };
            (*e, json!({ "hooks": [h] }))
        })
        .collect();
    let dir = claude_dir(home);
    Edit { path: dir.join("settings.json"), dir, kind: Kind::Groups(list) }
}

fn codex(home: &Path, port: u16) -> [Edit; 2] {
    let dir = home.join(".codex");
    let events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Stop", "SessionEnd"];
    // `notify` appends the JSON as the last argument: it becomes curl's --data-binary value.
    let notify = format!(
        "notify = [\"curl.exe\", \"-s\", \"-m\", \"3\", \"-H\", \"Content-Type: application/json\", \"{}\", \"--data-binary\"] {TOML_MARK}",
        url(port, "codex", "notify")
    );
    [
        Edit { dir: dir.clone(), path: dir.join("hooks.json"), kind: groups(port, "codex", &events, |c| json!({ "type": "command", "command": c })) },
        Edit { dir: dir.clone(), path: dir.join("config.toml"), kind: Kind::TomlLine("notify", notify) },
    ]
}

fn edits(id: &str, home: &Path, port: u16) -> Vec<Edit> {
    let cmd = |c: String| json!({ "type": "command", "command": c });
    match id {
        "claude" => vec![claude(home, port)],
        "codex" => codex(home, port).into(),
        "claude_limits" => {
            let dir = claude_dir(home);
            // Claude Code shows the command's output as the row: `-o NUL` keeps whatever answers on the port
            // (a 404 page, another program while Islet is not running) out of it.
            let line = json!({ "type": "command", "command": curl(port, "claude", "StatusLine").replacen("curl.exe -s", "curl.exe -s -o NUL", 1) });
            vec![Edit { dir: dir.clone(), path: dir.join("settings.json"), kind: Kind::Named("statusLine", line) }]
        }
        "t3" => {
            let mut v = vec![claude(home, port)];
            v.extend(codex(home, port));
            v
        }
        "gemini" => {
            let dir = home.join(".gemini");
            let gem = ["SessionStart", "BeforeAgent", "BeforeTool", "AfterTool", "AfterAgent", "Notification", "SessionEnd"];
            let ag: Map<String, Value> = ["SessionStart", "PreToolUse", "PostToolUse", "Stop"]
                .iter()
                .map(|e| (e.to_string(), json!([{ "hooks": [cmd(curl(port, "antigravity", e))] }])))
                .collect();
            vec![
                Edit {
                    dir: dir.clone(),
                    path: dir.join("settings.json"),
                    kind: groups(port, "gemini", &gem, |c| json!({ "name": "islet", "type": "command", "command": c })),
                },
                Edit { dir: dir.clone(), path: dir.join("config").join("hooks.json"), kind: Kind::Named("islet", Value::Object(ag)) },
            ]
        }
        "qwen" => {
            let dir = home.join(".qwen");
            let ev = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Notification", "Stop", "SessionEnd"];
            vec![Edit { dir: dir.clone(), path: dir.join("settings.json"), kind: groups(port, "qwen", &ev, cmd) }]
        }
        "cursor" => {
            let dir = home.join(".cursor");
            // Only events whose output may be empty (permission hooks would block on it).
            let ev = ["sessionStart", "postToolUse", "afterFileEdit", "afterShellExecution", "stop", "sessionEnd"];
            vec![Edit { dir: dir.clone(), path: dir.join("hooks.json"), kind: Kind::Flat(ev.iter().map(|e| (*e, json!({ "command": curl(port, "cursor", e) }))).collect()) }]
        }
        "copilot" => {
            let dir = home.join(".copilot");
            let ev = ["sessionStart", "userPromptSubmitted", "preToolUse", "postToolUse", "notification", "agentStop", "sessionEnd"];
            let hooks: Map<String, Value> = ev
                .iter()
                .map(|e| {
                    let ps = format!("[Console]::In.ReadToEnd() | curl.exe -s -m 3 -H 'Content-Type: application/json' --data-binary '@-' '{}'", url(port, "copilot", e));
                    (e.to_string(), json!([{ "type": "command", "bash": curl(port, "copilot", e), "powershell": ps, "timeoutSec": 5 }]))
                })
                .collect();
            let doc = json!({ "version": 1, "hooks": hooks });
            vec![Edit { dir: dir.clone(), path: dir.join("hooks").join("islet.json"), kind: Kind::Own(pretty(&doc)) }]
        }
        "opencode" => {
            let dir = home.join(".config").join("opencode");
            vec![Edit { dir: dir.clone(), path: dir.join("plugins").join("islet.js"), kind: Kind::Own(opencode_plugin(port)) }]
        }
        "hermes" => {
            let dir = home.join(".hermes");
            let mut b = format!("{BEGIN}\nhooks:\n");
            for e in ["on_session_start", "pre_llm_call", "pre_tool_call", "post_tool_call", "post_llm_call", "on_session_end"] {
                // Hermes splits the command like a shell (no shell runs): single-quote it for YAML.
                b += &format!("  {e}:\n    - command: '{}'\n", curl(port, "hermes", e));
            }
            b += END;
            vec![Edit { dir: dir.clone(), path: dir.join("config.yaml"), kind: Kind::Block(b, &["hooks"]) }]
        }
        "aider" => {
            let b = format!(
                "{BEGIN}\nnotifications: true\nnotifications-command: 'curl.exe -s -m 3 -X POST -H \"Content-Type: application/json\" -d \"{{}}\" \"{}\"'\n{END}",
                url(port, "aider", "waiting")
            );
            vec![Edit { dir: home.to_path_buf(), path: home.join(".aider.conf.yml"), kind: Kind::Block(b, &["notifications", "notifications-command"]) }]
        }
        _ => Vec::new(),
    }
}

fn opencode_plugin(port: u16) -> String {
    let base = format!("http://127.0.0.1:{port}/agent?source=opencode");
    format!(
        r#"// Added by Islet: reports OpenCode sessions to the island ({base}).
// Disconnect OpenCode in Islet's settings (or delete this file) to remove it.
const post = (event, body) =>
  fetch("{base}&event=" + event, {{
    method: "POST",
    headers: {{ "Content-Type": "application/json" }},
    body: JSON.stringify(body),
  }}).catch(() => {{}});

export const IsletPlugin = async ({{ directory }}) => ({{
  event: async ({{ event }}) => {{
    const p = event.properties || {{}};
    const session_id = p.sessionID || (p.info && p.info.id) || "";
    if (event.type === "session.idle") await post("idle", {{ session_id, cwd: directory }});
    else if (event.type === "permission.updated" || event.type === "permission.asked")
      await post("permission", {{ session_id, cwd: directory, message: p.title || "" }});
    else if (event.type === "session.deleted") await post("end", {{ session_id }});
  }},
  "tool.execute.before": async (input, output) =>
    post("tool", {{ session_id: input.sessionID, cwd: directory, tool_name: input.tool, tool_input: output.args }}),
}});
"#
    )
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

/// Removes our handlers from a `hooks` map (grouped or flat). True if something was removed.
fn strip(hooks: &mut Map<String, Value>) -> bool {
    let mut any = false;
    hooks.retain(|_, list| {
        let Some(arr) = list.as_array_mut() else { return true };
        let mut here = false;
        arr.retain_mut(|g| {
            if let Some(inner) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                let n = inner.len();
                inner.retain(|h| !ours(h));
                if inner.len() != n {
                    here = true;
                    return !inner.is_empty();
                }
                return true;
            }
            if ours(g) {
                here = true;
                return false;
            }
            true
        });
        any |= here;
        !(here && arr.is_empty())
    });
    any
}

/// New file text for `kind` (connect = `add`), `None` = delete the file, `Err` = leave it alone.
/// `old` is the current text (`None` = no file).
fn change(old: Option<&str>, kind: &Kind, add: bool) -> Result<Option<String>, String> {
    match kind {
        Kind::Own(content) => Ok(match (add, old) {
            (true, _) => Some(content.clone()),
            (false, Some(t)) if t.contains("127.0.0.1:") && t.contains("/agent?source=") => None,
            (false, o) => o.map(str::to_string),
        }),
        Kind::Block(block, keys) => {
            let text = strip_block(old.unwrap_or(""));
            if !add {
                return Ok(Some(text));
            }
            if let Some(k) = keys.iter().find(|k| text.lines().any(|l| l.starts_with(&format!("{k}:")))) {
                return Err(format!("already has a top-level `{k}:` entry; add Islet's lines by hand"));
            }
            let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
            Ok(Some(format!("{text}{sep}{block}\n")))
        }
        Kind::TomlLine(key, line) => {
            let text = old.unwrap_or("");
            let mut lines: Vec<&str> = text.lines().filter(|l| !(l.trim_start().starts_with(key) && l.trim_end().ends_with(TOML_MARK))).collect();
            if add {
                let first_table = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
                let taken = lines[..first_table].iter().any(|l| l.split('=').next().is_some_and(|k| k.trim() == *key));
                if !taken {
                    lines.insert(first_table, line);
                }
            }
            let mut out = lines.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            Ok(Some(out))
        }
        Kind::Groups(_) | Kind::Flat(_) | Kind::Named(..) => {
            let mut doc: Value = match old.map(str::trim) {
                None | Some("") => json!({}),
                Some(t) => serde_json::from_str(t).map_err(|e| format!("not valid JSON ({e}); left unchanged"))?,
            };
            let root = doc.as_object_mut().ok_or("not a JSON object; left unchanged")?;
            if let Kind::Named(key, _) = kind {
                match root.get(*key) {
                    Some(v) if ours(v) => {
                        root.remove(*key);
                    }
                    Some(_) if add => return Err(format!("already has its own `{key}`; left unchanged")),
                    _ => {}
                }
                if add && *key == "statusLine" && root.get("disableAllHooks") == Some(&Value::Bool(true)) {
                    return Err("`disableAllHooks` is on, so Claude Code runs no status line; left unchanged".into());
                }
            } else if let Some(h) = root.get_mut("hooks") {
                let h = h.as_object_mut().ok_or("`hooks` is not an object; left unchanged")?;
                if strip(h) && h.is_empty() {
                    root.remove("hooks");
                }
            }
            if add {
                match kind {
                    Kind::Named(key, v) => {
                        root.insert(key.to_string(), v.clone());
                    }
                    Kind::Groups(list) | Kind::Flat(list) => {
                        if matches!(kind, Kind::Flat(_)) && !root.contains_key("version") {
                            root.insert("version".into(), json!(1));
                        }
                        let hooks = root.entry("hooks").or_insert_with(|| json!({})).as_object_mut().ok_or("`hooks` is not an object")?;
                        for (ev, v) in list {
                            hooks.entry(ev.to_string()).or_insert_with(|| json!([])).as_array_mut().ok_or(format!("`hooks.{ev}` is not a list"))?.push(v.clone());
                        }
                    }
                    _ => {}
                }
            }
            // A config file is never deleted, even when only `{}` is left: it may have been the user's.
            Ok(Some(pretty(&doc)))
        }
    }
}

fn strip_block(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for l in text.lines() {
        if l.starts_with("# islet:begin") {
            inside = true;
        } else if inside && l.trim() == END {
            inside = false;
        } else if !inside {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// True when the part of a file that `kind` edits holds `pat` (one of our entries). JSON kinds look only at
/// their own key, so the Claude hooks and the Claude status line in one file are told apart.
fn holds(kind: &Kind, text: &str, pat: &str) -> bool {
    let part = |key: &str| serde_json::from_str::<Value>(text).ok().and_then(|d| d.get(key).map(Value::to_string)).is_some_and(|s| s.contains(pat));
    match kind {
        Kind::Groups(_) | Kind::Flat(_) => part("hooks"),
        Kind::Named(key, _) => part(key),
        _ => text.contains(pat),
    }
}

/// True when a file's text holds one of our hooks (any port).
fn holds_ours(t: &str) -> bool {
    t.contains("/agent?source=") || t.contains(TOML_MARK)
}

/// Writes `new` over `path` (atomic replace). Returns true if the file changed. The user's own version is backed
/// up first; a file that already holds our hooks is not, so the backup keeps the copy from before Islet.
fn write(path: &Path, old: Option<&str>, new: Option<String>) -> Result<bool, String> {
    if new.as_deref() == old {
        return Ok(false);
    }
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    if old.is_some_and(|t| !holds_ours(t)) {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".islet-backup");
        std::fs::copy(path, PathBuf::from(bak)).map_err(err)?;
    }
    match new {
        None => std::fs::remove_file(path).map_err(err)?,
        Some(text) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(err)?;
            }
            let mut tmp = path.as_os_str().to_owned();
            tmp.push(".islet-tmp");
            let tmp = PathBuf::from(tmp);
            std::fs::write(&tmp, text).map_err(err)?;
            std::fs::rename(&tmp, path).map_err(err)?;
        }
    }
    Ok(true)
}

/// Result of a connect / disconnect.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Files written or removed.
    pub changed: Vec<PathBuf>,
    /// Files left alone, with why.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Connects (`add`) or disconnects connector `id` for the user whose home folder is `home`.
/// `Err` = unknown connector or the agent is not installed.
pub fn run(id: &str, home: &Path, port: u16, add: bool) -> Result<Outcome, String> {
    let list = edits(id, home, port);
    if list.is_empty() {
        return Err(format!("unknown agent `{id}`"));
    }
    let mut out = Outcome::default();
    let mut installed = false;
    for e in &list {
        if !e.dir.is_dir() {
            continue;
        }
        installed = true;
        let old = match std::fs::read_to_string(&e.path) {
            Ok(t) => Some(t),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                out.skipped.push((e.path.clone(), err.to_string()));
                continue;
            }
        };
        if old.is_none() && !add {
            continue;
        }
        match change(old.as_deref(), &e.kind, add).and_then(|new| write(&e.path, old.as_deref(), new)) {
            Ok(true) => out.changed.push(e.path.clone()),
            Ok(false) => {}
            Err(why) => out.skipped.push((e.path.clone(), why)),
        }
    }
    if !installed {
        return Err(format!("not installed ({} not found)", list[0].dir.display()));
    }
    Ok(out)
}

/// Connector `id` for the user whose home is `home`: Some(true) when one of its files holds our hook for `port`,
/// Some(false) when the agent is installed but not connected (or its hooks post to another port), None when it is
/// not installed (or unknown).
pub fn state(id: &str, home: &Path, port: u16) -> Option<bool> {
    let list = edits(id, home, port);
    if !list.iter().any(|e| e.dir.is_dir()) {
        return None;
    }
    let ours = format!("127.0.0.1:{port}/agent?source=");
    Some(list.iter().any(|e| std::fs::read_to_string(&e.path).is_ok_and(|t| holds(&e.kind, &t, &ours))))
}

/// After `tools.port` changed: rewrites every hook file that holds our hooks so they post to `port`. Files without
/// our hooks are left alone. Returns the files rewritten, and the ones that failed with why.
pub fn repoint(home: &Path, port: u16) -> Outcome {
    let mut out = Outcome::default();
    let mut seen = Vec::new();
    for (id, _) in CONNECTORS {
        for e in edits(id, home, port) {
            // One file can hold two connectors' parts (Claude hooks + status line): each is repointed on its own.
            let k = (e.path.clone(), std::mem::discriminant(&e.kind));
            if seen.contains(&k) {
                continue;
            }
            seen.push(k);
            let Ok(old) = std::fs::read_to_string(&e.path) else { continue };
            if !holds_ours(&old) || !holds(&e.kind, &old, "/agent?source=") {
                continue;
            }
            match change(Some(&old), &e.kind, true).and_then(|new| write(&e.path, Some(&old), new)) {
                Ok(true) => out.changed.push(e.path),
                Ok(false) => {}
                Err(why) => out.skipped.push((e.path, why)),
            }
        }
    }
    out
}

/// Uninstall: Disconnect every connector (our entries at any port). Agents that are not installed are skipped.
pub fn disconnect_all(home: &Path) -> Outcome {
    let mut out = Outcome::default();
    for (id, _) in CONNECTORS {
        if let Ok(o) = run(id, home, 0, false) {
            out.changed.extend(o.changed);
            out.skipped.extend(o.skipped);
        }
    }
    out
}

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh temp "home" for one test.
    fn home(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("islet-agents-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn read(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn claude_keeps_other_hooks_and_is_idempotent() {
        let h = home("claude");
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        let f = h.join(".claude/settings.json");
        let user = json!({
            "model": "x",
            "hooks": {
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "lint.sh" }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }]
            }
        });
        std::fs::write(&f, pretty(&user)).unwrap();
        let o = run("claude", &h, 47900, true).unwrap();
        assert_eq!(o.changed, vec![f.clone()]);
        assert_eq!(read(&h.join(".claude/settings.json.islet-backup")), user, "backup first");
        let d = read(&f);
        assert_eq!(d["model"], "x");
        assert_eq!(d["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
        assert_eq!(d["hooks"]["PreToolUse"][1]["hooks"][0]["url"], "http://127.0.0.1:47900/agent?source=claude&event=PreToolUse");
        assert_eq!(d["hooks"]["SessionStart"][0]["hooks"][0]["type"], "command");
        // Connect again: nothing changes, nothing is rewritten.
        assert_eq!(run("claude", &h, 47900, true).unwrap().changed.len(), 0);
        // Port change: replaced, not duplicated.
        run("claude", &h, 48000, true).unwrap();
        let d = read(&f);
        assert_eq!(d["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert!(d.to_string().contains("48000") && !d.to_string().contains("47900"));
        // Disconnect: exactly the user's file again.
        run("claude", &h, 48000, false).unwrap();
        assert_eq!(read(&f), user);
        assert_eq!(run("claude", &h, 48000, false).unwrap().changed.len(), 0);
        // Uninstall removes ours at any port and skips agents that are not installed.
        run("claude", &h, 47901, true).unwrap();
        assert_eq!(disconnect_all(&h).changed, vec![f.clone()]);
        assert_eq!(read(&f), user);
    }

    #[test]
    fn created_files_go_away_and_bad_files_stay() {
        let h = home("fresh");
        std::fs::create_dir_all(h.join(".cursor")).unwrap();
        run("cursor", &h, 47900, true).unwrap();
        let d = read(&h.join(".cursor/hooks.json"));
        assert_eq!(d["version"], 1);
        assert_eq!(d["hooks"]["stop"][0]["command"].as_str().unwrap(), curl(47900, "cursor", "stop"));
        run("cursor", &h, 47900, false).unwrap();
        assert_eq!(read(&h.join(".cursor/hooks.json")), json!({ "version": 1 }));

        std::fs::create_dir_all(h.join(".qwen")).unwrap();
        std::fs::write(h.join(".qwen/settings.json"), "{ // comment\n}").unwrap();
        let o = run("qwen", &h, 47900, true).unwrap();
        assert!(o.changed.is_empty() && o.skipped.len() == 1);
        assert_eq!(std::fs::read_to_string(h.join(".qwen/settings.json")).unwrap(), "{ // comment\n}");
        assert!(run("hermes", &h, 47900, true).unwrap_err().contains("not installed"));
        assert!(run("nope", &h, 47900, true).is_err());
    }

    #[test]
    fn codex_toml_and_t3() {
        let h = home("codex");
        std::fs::create_dir_all(h.join(".codex")).unwrap();
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        let toml = "model = \"o\"\n\n[profiles.x]\nmodel = \"y\"\n";
        std::fs::write(h.join(".codex/config.toml"), toml).unwrap();
        let o = run("t3", &h, 47900, true).unwrap();
        assert_eq!(o.changed.len(), 3, "{o:?}");
        let t = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[2].starts_with("notify = [\"curl.exe\"") && lines[3] == "[profiles.x]", "{t}");
        assert_eq!(read(&h.join(".codex/hooks.json"))["hooks"]["PermissionRequest"][0]["hooks"][0]["type"], "command");
        run("codex", &h, 47900, false).unwrap();
        assert_eq!(std::fs::read_to_string(h.join(".codex/config.toml")).unwrap(), toml);
        assert_eq!(read(&h.join(".codex/hooks.json")), json!({}));
        // A user's own notify is kept and ours is not added.
        let theirs = "notify = [\"notify-send\"]\n";
        std::fs::write(h.join(".codex/config.toml"), theirs).unwrap();
        run("codex", &h, 47900, true).unwrap();
        assert_eq!(std::fs::read_to_string(h.join(".codex/config.toml")).unwrap(), theirs);
        run("t3", &h, 47900, false).unwrap();
        assert_eq!(read(&h.join(".claude/settings.json")), json!({}));
    }

    #[test]
    fn yaml_blocks_and_own_files() {
        let h = home("yaml");
        std::fs::create_dir_all(h.join(".hermes")).unwrap();
        let cfg = "model: hermes-4\ntoolsets: [web]";
        std::fs::write(h.join(".hermes/config.yaml"), cfg).unwrap();
        run("hermes", &h, 47900, true).unwrap();
        let t = std::fs::read_to_string(h.join(".hermes/config.yaml")).unwrap();
        assert!(t.starts_with("model: hermes-4\ntoolsets: [web]\n# islet:begin") && t.contains("  pre_tool_call:\n    - command: 'curl.exe"));
        run("hermes", &h, 47900, true).unwrap();
        assert_eq!(std::fs::read_to_string(h.join(".hermes/config.yaml")).unwrap(), t, "idempotent");
        run("hermes", &h, 47900, false).unwrap();
        assert_eq!(std::fs::read_to_string(h.join(".hermes/config.yaml")).unwrap(), format!("{cfg}\n"));
        std::fs::write(h.join(".hermes/config.yaml"), "hooks:\n  pre_tool_call: []\n").unwrap();
        assert_eq!(run("hermes", &h, 47900, true).unwrap().skipped.len(), 1, "never merges into a user's hooks block");

        run("aider", &h, 47900, true).unwrap();
        assert!(std::fs::read_to_string(h.join(".aider.conf.yml")).unwrap().contains("event=waiting"));
        run("aider", &h, 47900, false).unwrap();
        assert_eq!(std::fs::read_to_string(h.join(".aider.conf.yml")).unwrap(), "");

        std::fs::create_dir_all(h.join(".copilot")).unwrap();
        std::fs::create_dir_all(h.join(".config/opencode")).unwrap();
        run("copilot", &h, 47900, true).unwrap();
        run("opencode", &h, 47900, true).unwrap();
        assert_eq!(read(&h.join(".copilot/hooks/islet.json"))["hooks"]["agentStop"][0]["timeoutSec"], 5);
        assert!(std::fs::read_to_string(h.join(".config/opencode/plugins/islet.js")).unwrap().contains("export const IsletPlugin"));
        run("copilot", &h, 47900, false).unwrap();
        run("opencode", &h, 47900, false).unwrap();
        assert!(!h.join(".copilot/hooks/islet.json").exists() && !h.join(".config/opencode/plugins/islet.js").exists());
    }

    #[test]
    fn gemini_and_antigravity() {
        let h = home("gemini");
        std::fs::create_dir_all(h.join(".gemini/config")).unwrap();
        let other = json!({ "lint": { "PreToolUse": [{ "hooks": [{ "command": "x" }] }] } });
        std::fs::write(h.join(".gemini/config/hooks.json"), pretty(&other)).unwrap();
        run("gemini", &h, 47900, true).unwrap();
        let ag = read(&h.join(".gemini/config/hooks.json"));
        assert_eq!(ag["lint"], other["lint"]);
        assert!(ag["islet"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap().contains("source=antigravity&event=Stop"));
        assert_eq!(read(&h.join(".gemini/settings.json"))["hooks"]["BeforeTool"][0]["hooks"][0]["name"], "islet");
        run("gemini", &h, 47900, false).unwrap();
        assert_eq!(read(&h.join(".gemini/config/hooks.json")), other);
        assert_eq!(read(&h.join(".gemini/settings.json")), json!({}));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn state_follows_connect() {
        let h = home("state");
        assert_eq!(state("cursor", &h, 47900), None);
        std::fs::create_dir_all(h.join(".cursor")).unwrap();
        assert_eq!(state("cursor", &h, 47900), Some(false));
        run("cursor", &h, 47900, true).unwrap();
        assert_eq!(state("cursor", &h, 47900), Some(true));
        assert_eq!(state("cursor", &h, 47901), Some(false), "hooks on another port do not count");
        run("cursor", &h, 47900, false).unwrap();
        assert_eq!(state("cursor", &h, 47900), Some(false));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn repoint_follows_port_and_backup_keeps_original() {
        let h = home("repoint");
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        std::fs::create_dir_all(h.join(".qwen")).unwrap();
        let original = pretty(&json!({ "model": "x" }));
        std::fs::write(h.join(".claude/settings.json"), &original).unwrap();
        std::fs::write(h.join(".qwen/settings.json"), &original).unwrap();
        run("claude", &h, 47900, true).unwrap();
        let out = repoint(&h, 47901);
        assert_eq!(out.changed, vec![h.join(".claude/settings.json")], "only files holding our hooks");
        assert_eq!(state("claude", &h, 47901), Some(true));
        assert!(!std::fs::read_to_string(h.join(".claude/settings.json")).unwrap().contains(":47900/"));
        assert_eq!(std::fs::read_to_string(h.join(".qwen/settings.json")).unwrap(), original);
        assert_eq!(std::fs::read_to_string(h.join(".claude/settings.json.islet-backup")).unwrap(), original, "backup is the pre-Islet file");
        run("claude", &h, 47901, false).unwrap();
        assert_eq!(std::fs::read_to_string(h.join(".claude/settings.json.islet-backup")).unwrap(), original);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn claude_limits_status_line() {
        let h = home("claude_limits");
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        let f = h.join(".claude/settings.json");
        // The user's own status line is never replaced.
        std::fs::write(&f, pretty(&json!({ "statusLine": { "type": "command", "command": "mine.sh" } }))).unwrap();
        let o = run("claude_limits", &h, 47900, true).unwrap();
        assert!(o.changed.is_empty() && o.skipped.len() == 1);
        assert_eq!(read(&f)["statusLine"]["command"], "mine.sh");
        // Without one: added, and told apart from the hooks in the same file.
        std::fs::write(&f, "{}").unwrap();
        run("claude_limits", &h, 47900, true).unwrap();
        let cmd = read(&f)["statusLine"]["command"].as_str().unwrap().to_string();
        assert!(cmd.contains("127.0.0.1:47900/agent?source=claude&event=StatusLine") && cmd.starts_with("curl.exe -s -o NUL "));
        assert_eq!(state("claude_limits", &h, 47900), Some(true));
        assert_eq!(state("claude", &h, 47900), Some(false));
        // A port change repoints the status line without adding hooks nobody connected.
        repoint(&h, 47901);
        let d = read(&f);
        assert!(d["statusLine"].to_string().contains(":47901/") && d.get("hooks").is_none());
        run("claude", &h, 47901, true).unwrap();
        run("claude_limits", &h, 47901, false).unwrap();
        let d = read(&f);
        assert!(d.get("statusLine").is_none() && d.get("hooks").is_some());
        assert_eq!(state("claude", &h, 47901), Some(true));
        // Hooks and status lines turned off: refused, so the page never says Connected for nothing.
        std::fs::write(&f, "{\"disableAllHooks\": true}").unwrap();
        let o = run("claude_limits", &h, 47901, true).unwrap();
        assert!(o.changed.is_empty() && o.skipped.len() == 1);
        let _ = std::fs::remove_dir_all(&h);
    }
}
