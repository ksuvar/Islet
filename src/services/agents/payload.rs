//! Hook payloads from every connector, normalized to one `AgentEvent`.
//!
//! Connectors put the event name in the URL (`/agent?source=claude&event=PreToolUse`) because some agents do
//! not repeat it in the body; otherwise it comes from the body (`hook_event_name`, `hookEventName`, `event`,
//! `type`, `state`). Field names differ per agent (snake_case, camelCase, kebab-case); `field` tries them all.
//!
//! Kinds: "start" (session opened, not shown yet), "prompt" (the user sent a prompt: working, `text` = the
//! prompt), "tool" (a tool is about to run: working, `tool` + `detail`), "working" (still busy, e.g. a tool
//! finished or a permission was granted), "needs_input" (permission / question), "done" (turn finished),
//! "end" (session closed). Unknown events return `None` and are ignored.
//!
//! Custom agents POST `{"session": "...", "state": "working|needs_input|done|end", "title": "...",
//! "text": "...", "tool": "...", "file": "...", "cwd": "..."}` to `/agent?source=<name>`.

use crate::event::AgentEvent;
use serde_json::Value;

/// Longest text kept from a payload (titles, prompts, commands): the island shows one line anyway.
const MAX_TEXT: usize = 200;

/// First string found under any of `keys` (dotted paths reach into objects: "toolCall.name").
fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| {
        let mut cur = v;
        for part in k.split('.') {
            cur = cur.get(part)?;
        }
        match cur {
            Value::String(s) if !s.is_empty() => Some(s.as_str()),
            Value::Array(a) => a.iter().find_map(Value::as_str).filter(|s| !s.is_empty()),
            _ => None,
        }
    })
}

/// One line, at most `MAX_TEXT` characters.
fn clip(s: &str) -> String {
    let line = s.trim().lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut out: String = line.chars().take(MAX_TEXT).collect();
    if line.chars().count() > MAX_TEXT {
        out.push('…');
    }
    out
}

/// Tool arguments: an object, or a JSON string holding one (some agents send `toolArgs` as text).
fn tool_input(v: &Value) -> Value {
    for k in ["tool_input", "toolInput", "toolArgs", "tool_args", "toolCall.args", "args", "input"] {
        let mut cur = Some(v);
        for part in k.split('.') {
            cur = cur.and_then(|c| c.get(part));
        }
        match cur {
            Some(Value::Object(_)) => return cur.cloned().unwrap_or_default(),
            Some(Value::String(s)) => {
                if let Ok(o @ Value::Object(_)) = serde_json::from_str(s) {
                    return o;
                }
            }
            _ => {}
        }
    }
    Value::Null
}

/// "PreToolUse" / "pre_tool_use" / "session.idle" / "agent:stop" -> "pretooluse" / "sessionidle" / "agentstop".
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

fn kind_of(event: &str, v: &Value) -> Option<&'static str> {
    Some(match squash(event).as_str() {
        "sessionstart" | "onsessionstart" | "start" | "sessioncreated" => "start",
        "userpromptsubmit" | "userpromptsubmitted" | "beforeagent" | "prellmcall" | "beforesubmitprompt" | "prompt" => "prompt",
        "pretooluse" | "beforetool" | "pretoolcall" | "beforeshellexecution" | "beforemcpexecution" | "tool" => "tool",
        "posttooluse" | "posttoolusefailure" | "aftertool" | "posttoolcall" | "aftershellexecution" | "aftermcpexecution"
        | "afterfileedit" | "preinvocation" | "postinvocation" | "working" | "busy" => "working",
        "permissionrequest" | "permission" | "permissionasked" | "permissionupdated" | "needsinput" | "needsyou" | "ask" => "needs_input",
        "notification" => {
            // Claude / Qwen: permission_prompt and elicitation_dialog need the user; idle_prompt only repeats
            // that a finished session waits; auth_success is noise.
            let t = field(v, &["notification_type", "notificationType", "type"]).map(squash).unwrap_or_default();
            if t.contains("idle") || t.contains("auth") {
                return None;
            }
            "needs_input"
        }
        "stop" | "agentstop" | "afteragent" | "postllmcall" | "idle" | "sessionidle" | "done" | "finished" | "waiting"
        | "notify" | "agentturncomplete" => "done",
        "sessionend" | "onsessionend" | "end" | "sessiondeleted" | "exit" => "end",
        _ => return None,
    })
}

/// Normalizes one hook call. `event` is the `event` query parameter, if any.
pub fn normalize(source: &str, event: Option<&str>, v: &Value) -> Option<AgentEvent> {
    let name = event
        .filter(|e| !e.is_empty())
        .or_else(|| field(v, &["hook_event_name", "hookEventName", "event", "type", "state", "status"]))?;
    let kind = kind_of(name, v)?;
    let input = tool_input(v);
    let tool = field(v, &["tool_name", "toolName", "toolCall.name", "tool"]).unwrap_or_default();
    let detail = field(&input, &["file_path", "filePath", "notebook_path", "path", "file", "command", "cmd", "url", "pattern"])
        .or_else(|| field(v, &["file_path", "filePath", "file", "command"]))
        .unwrap_or_default();
    let text = match kind {
        "prompt" => field(v, &["prompt", "lastUserInput", "extra.user_message", "user_message", "initialPrompt", "text", "input-messages"]),
        _ => field(v, &["message", "text", "last_assistant_message", "last-assistant-message", "title"]),
    }
    .unwrap_or_default();
    Some(AgentEvent {
        agent: source.to_string(),
        session: clip(
            field(v, &["session_id", "sessionId", "sessionID", "conversation_id", "conversationId", "thread-id", "thread_id", "threadId", "session"])
                .unwrap_or_default(),
        ),
        kind: kind.to_string(),
        text: clip(text),
        cwd: field(v, &["cwd", "workspace_roots", "workspacePaths", "directory", "project_dir"]).unwrap_or_default().to_string(),
        tool: clip(tool),
        detail: clip(detail),
        title: clip(field(v, &["session_title", "sessionTitle"]).or(if kind == "prompt" { None } else { field(v, &["title"]) }).unwrap_or_default()),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_events() {
        let e = normalize("claude", Some("PreToolUse"), &json!({"session_id": "s1", "cwd": "C:\\src\\shop", "hook_event_name": "PreToolUse",
            "tool_name": "Edit", "tool_input": {"file_path": "C:\\src\\shop\\cart.rs", "old_string": "a"}}))
        .unwrap();
        assert_eq!((e.kind.as_str(), e.session.as_str(), e.tool.as_str()), ("tool", "s1", "Edit"));
        assert_eq!(e.detail, "C:\\src\\shop\\cart.rs");
        assert_eq!(e.cwd, "C:\\src\\shop");
        let p = normalize("claude", None, &json!({"session_id": "s1", "hook_event_name": "UserPromptSubmit", "prompt": "\n Fix the tax rounding\nat checkout"})).unwrap();
        assert_eq!((p.kind.as_str(), p.text.as_str(), p.title.as_str()), ("prompt", "Fix the tax rounding", ""));
        let n = normalize("claude", Some("Notification"), &json!({"session_id": "s1", "notification_type": "permission_prompt", "message": "Claude needs your permission to use Bash"})).unwrap();
        assert_eq!(n.kind, "needs_input");
        assert!(normalize("claude", Some("Notification"), &json!({"notification_type": "idle_prompt"})).is_none());
        assert_eq!(normalize("claude", Some("Stop"), &json!({"session_id": "s1"})).unwrap().kind, "done");
        assert_eq!(normalize("claude", Some("SessionEnd"), &json!({"session_id": "s1", "reason": "other"})).unwrap().kind, "end");
        assert!(normalize("claude", Some("SubagentStop"), &json!({})).is_none());
        assert!(normalize("claude", None, &json!({})).is_none());
        let b = normalize("claude", Some("PreToolUse"), &json!({"tool_name": "Bash", "tool_input": {"command": "cargo test\n--all"}})).unwrap();
        assert_eq!(b.detail, "cargo test");
    }

    #[test]
    fn other_agents() {
        // Copilot: camelCase and toolArgs as a JSON string.
        let c = normalize("copilot", Some("preToolUse"), &json!({"sessionId": "c9", "cwd": "D:\\api", "toolName": "edit", "toolArgs": "{\"path\":\"src/x.ts\"}"})).unwrap();
        assert_eq!((c.session.as_str(), c.tool.as_str(), c.detail.as_str()), ("c9", "edit", "src/x.ts"));
        // Antigravity: conversationId, toolCall {name, args}, workspacePaths.
        let a = normalize("antigravity", Some("PreToolUse"), &json!({"conversationId": "g1", "workspacePaths": ["E:\\web"], "toolCall": {"name": "run_command", "args": {"command": "npm test"}}})).unwrap();
        assert_eq!((a.session.as_str(), a.cwd.as_str(), a.tool.as_str(), a.detail.as_str()), ("g1", "E:\\web", "run_command", "npm test"));
        // Codex notify: kebab-case, event from the URL.
        let x = normalize("codex", Some("notify"), &json!({"type": "agent-turn-complete", "thread-id": "t7", "cwd": "C:\\x", "last-assistant-message": "All tests pass."})).unwrap();
        assert_eq!((x.kind.as_str(), x.session.as_str(), x.text.as_str()), ("done", "t7", "All tests pass."));
        // Hermes: user message under `extra`.
        let h = normalize("hermes", Some("pre_llm_call"), &json!({"session_id": "h", "extra": {"user_message": "Summarise the logs"}})).unwrap();
        assert_eq!((h.kind.as_str(), h.text.as_str()), ("prompt", "Summarise the logs"));
        // Cursor: afterFileEdit has the file at the top level.
        let k = normalize("cursor", Some("afterFileEdit"), &json!({"conversation_id": "k", "file_path": "a.py", "workspace_roots": ["C:\\p"]})).unwrap();
        assert_eq!((k.kind.as_str(), k.detail.as_str(), k.cwd.as_str()), ("working", "a.py", "C:\\p"));
        // Aider: no body at all.
        assert_eq!(normalize("aider", Some("waiting"), &Value::Null).unwrap().kind, "done");
        // Custom agents: `state` in the body.
        let u = normalize("render", None, &json!({"session": "job-4", "state": "needs_input", "title": "Nightly render", "text": "Pick a codec"})).unwrap();
        assert_eq!((u.kind.as_str(), u.title.as_str(), u.text.as_str()), ("needs_input", "Nightly render", "Pick a codec"));
    }

    #[test]
    fn long_text_is_clipped() {
        let long = "x".repeat(500);
        let e = normalize("claude", Some("UserPromptSubmit"), &json!({"prompt": long})).unwrap();
        assert_eq!(e.text.chars().count(), MAX_TEXT + 1);
    }
}
