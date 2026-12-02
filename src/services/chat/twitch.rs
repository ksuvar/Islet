//! Twitch chat, read-only and anonymous: IRC over WebSocket (`ws://irc-ws.chat.twitch.tv:80`) with the
//! anonymous `justinfan` login Twitch documents for read-only clients. No account, no token.

use super::{Msg, Src, send_msgs, send_status};
use crate::event::Sender;
use crate::services::ws::{Conn, Link};
use std::time::Duration;

/// "#Name", "twitch.tv/name", "https://www.twitch.tv/name/..." -> "name"; None when it is not a login name.
pub fn channel(input: &str) -> Option<String> {
    let s = input.trim().trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").trim_start_matches("m.");
    let s = s.strip_prefix("twitch.tv/").unwrap_or(s).trim_start_matches('#');
    let name = s.split(['/', '?']).next().unwrap_or_default().to_ascii_lowercase();
    (!name.is_empty() && name.len() <= 25 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).then_some(name)
}

/// IRCv3 tag value unescaping (`\s` space, `\:` semicolon, `\\` backslash).
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some(':') => out.push(';'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// One IRC line: a chat message (`PRIVMSG`), or None for everything else.
pub fn parse(line: &str) -> Option<Msg> {
    let (tags, rest) = match line.strip_prefix('@') {
        Some(l) => l.split_once(' ')?,
        None => ("", line),
    };
    let rest = rest.strip_prefix(':')?;
    let (prefix, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix("PRIVMSG ")?;
    let (_, text) = rest.split_once(" :")?;
    let tag = |k: &str| tags.split(';').find_map(|t| t.strip_prefix(k)?.strip_prefix('=')).map(unescape).filter(|v| !v.is_empty());
    let login = prefix.split('!').next().unwrap_or_default();
    let mut text = text.to_string();
    // "/me" messages: \x01ACTION text\x01.
    if let Some(a) = text.strip_prefix("\u{1}ACTION ") {
        text = a.trim_end_matches('\u{1}').to_string();
    }
    Some(Msg { src: Src::Twitch, name: tag("display-name").unwrap_or_else(|| login.to_string()), color: tag("color").unwrap_or_default(), text })
}

/// The connection thread: (re)connects with back-off until stopped.
pub fn run(link: Link, chan: String, out: Sender) {
    let mut wait = 2;
    loop {
        let mut joined = false;
        let r: std::io::Result<()> = Conn::connect("irc-ws.chat.twitch.tv", 80, "/", None).and_then(|mut c| {
            link.publish(Some(&c));
            let nick = format!("justinfan{}", 10000 + std::process::id() % 80000);
            for l in ["CAP REQ :twitch.tv/tags".to_string(), "PASS SCHMOOPIIE".into(), format!("NICK {nick}"), format!("JOIN #{chan}")] {
                c.send(&l)?;
            }
            loop {
                let text = c.next()?;
                let mut batch = Vec::new();
                for line in text.split("\r\n").filter(|l| !l.is_empty()) {
                    if let Some(p) = line.strip_prefix("PING") {
                        c.send(&format!("PONG{p}"))?;
                    } else if line.contains(" JOIN #") && !joined {
                        joined = true;
                        send_status(&out, Src::Twitch, "live");
                    } else if let Some(m) = parse(line) {
                        batch.push(m);
                    }
                }
                send_msgs(&out, batch);
            }
        });
        link.publish(None);
        if link.stopped() {
            return;
        }
        if let Err(e) = r {
            crate::log_info!("twitch chat: disconnected ({e})");
        }
        send_status(&out, Src::Twitch, "error");
        wait = if joined { 2 } else { (wait * 2).min(60) };
        if !link.sleep(Duration::from_secs(wait)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_names() {
        assert_eq!(channel("  #SomeOne_1 ").as_deref(), Some("someone_1"));
        assert_eq!(channel("https://www.twitch.tv/abc/videos?x=1").as_deref(), Some("abc"));
        assert_eq!(channel("twitch.tv/xyz").as_deref(), Some("xyz"));
        assert_eq!(channel(""), None);
        assert_eq!(channel("bad name"), None);
        assert_eq!(channel(&"a".repeat(26)), None);
    }

    #[test]
    fn parses_privmsg_with_tags() {
        let l = r"@badge-info=;color=#1E90FF;display-name=Some\sOne;emotes= :someone!someone@someone.tmi.twitch.tv PRIVMSG #chan :hello :) there";
        let m = parse(l).unwrap();
        assert_eq!((m.name.as_str(), m.color.as_str(), m.text.as_str()), ("Some One", "#1E90FF", "hello :) there"));
        let m = parse(":bob!bob@bob.tmi.twitch.tv PRIVMSG #chan :\u{1}ACTION waves\u{1}").unwrap();
        assert_eq!((m.name.as_str(), m.color.as_str(), m.text.as_str()), ("bob", "", "waves"));
        assert!(parse(":tmi.twitch.tv 001 justinfan1 :Welcome").is_none());
        assert!(parse("PING :tmi.twitch.tv").is_none());
        assert!(parse("@a=b :x!x@x JOIN #chan").is_none());
    }
}
