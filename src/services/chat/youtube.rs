//! YouTube live chat without an API key or account: the same public web endpoints the youtube.com chat
//! pop-out uses. The channel's `/live` page names the running broadcast, the `live_chat` page carries the
//! first continuation token and the web client's public settings, and `youtubei/v1/live_chat/get_live_chat`
//! returns new messages plus the next token and how long to wait (polled no faster than 1/s, only while the
//! chat drawer is open).
//! shortcut: these endpoints are undocumented and may change; the official Data API needs a user's API key
//! and quota. If this breaks, fall back to the Data API (`liveChatMessages.list`) with a key setting.

use super::{Msg, Src, send_msgs, send_status};
use crate::event::Sender;
use crate::services::ws::Link;
use serde_json::{Value, json};
use std::io;
use std::time::Duration;

/// What the setting points at.
#[derive(Debug, PartialEq)]
pub enum Target {
    Video(String),
    /// A page whose canonical link is the live video (`/@handle/live`, `/channel/UC.../live`).
    LivePage(String),
}

fn is_video_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_handle(s: &str) -> bool {
    (3..=100).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// A handle (@name), channel id (UC...), channel/video URL or video id.
pub fn target(input: &str) -> Option<Target> {
    let s = input.trim();
    let path = s.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").trim_start_matches("m.");
    if let Some(id) = path.strip_prefix("youtu.be/") {
        return Some(id.split(['?', '/']).next().filter(|i| is_video_id(i))?).map(|i| Target::Video(i.into()));
    }
    let path = path.strip_prefix("youtube.com").unwrap_or(path).trim_start_matches('/');
    if let Some(q) = path.strip_prefix("watch?").or_else(|| path.strip_prefix("live_chat?")) {
        let v = q.split('&').find_map(|p| p.strip_prefix("v="))?;
        return is_video_id(v).then(|| Target::Video(v.into()));
    }
    if let Some(id) = path.strip_prefix("live/").or_else(|| path.strip_prefix("shorts/")) {
        return Some(id.split(['?', '/']).next().filter(|i| is_video_id(i))?).map(|i| Target::Video(i.into()));
    }
    let first = path.split(['/', '?']).next().unwrap_or_default();
    if let Some(h) = first.strip_prefix('@') {
        return is_handle(h).then(|| Target::LivePage(format!("https://www.youtube.com/@{h}/live")));
    }
    let id = if first == "channel" { path.split('/').nth(1).unwrap_or_default() } else { first };
    if id.len() == 24 && id.starts_with("UC") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Some(Target::LivePage(format!("https://www.youtube.com/channel/{id}/live")));
    }
    if is_video_id(path) {
        return Some(Target::Video(path.into()));
    }
    // A bare handle without "@".
    (first == path && is_handle(path)).then(|| Target::LivePage(format!("https://www.youtube.com/@{path}/live")))
}

/// The value of `"key":"<value>"` after `from` in a page.
fn json_str<'a>(page: &'a str, key: &str, from: usize) -> Option<&'a str> {
    let pat = format!("\"{key}\":\"");
    let at = page.get(from..)?.find(&pat)? + from + pat.len();
    let end = page[at..].find('"')?;
    Some(&page[at..at + end])
}

/// The live video named by a channel's `/live` page (its canonical link is a watch URL while live).
pub fn live_video(page: &str) -> Option<String> {
    let at = page.find("<link rel=\"canonical\" href=\"")?;
    let href = page[at + 28..].split('"').next()?;
    let v = href.split("watch?v=").nth(1)?;
    is_video_id(v).then(|| v.to_string())
}

/// From the `live_chat` page: (api key, client version, first continuation).
pub fn chat_page(page: &str) -> Option<(String, String, String)> {
    let key = json_str(page, "INNERTUBE_API_KEY", 0)?;
    let ver = json_str(page, "INNERTUBE_CONTEXT_CLIENT_VERSION", 0).or_else(|| json_str(page, "clientVersion", 0))?;
    let data = page.find("ytInitialData")?;
    let cont = json_str(page, "continuation", data)?;
    Some((key.into(), ver.into(), cont.into()))
}

fn runs(v: &Value) -> String {
    if let Some(s) = v["simpleText"].as_str() {
        return s.into();
    }
    let mut out = String::new();
    for r in v["runs"].as_array().into_iter().flatten() {
        if let Some(t) = r["text"].as_str() {
            out += t;
        } else if let Some(e) = r.get("emoji") {
            // Unicode emoji carry their character as the id; custom channel emoji have a ":shortcut:".
            let id = e["emojiId"].as_str().unwrap_or_default();
            let custom = e["isCustomEmoji"].as_bool() == Some(true) || id.len() > 8;
            out += if custom { e["shortcuts"][0].as_str().unwrap_or_default() } else { id };
        }
    }
    out
}

/// One `get_live_chat` response: (messages, next continuation, wait ms). None = the chat has ended.
pub fn chat_response(v: &Value) -> Option<(Vec<Msg>, String, u64)> {
    let lc = &v["continuationContents"]["liveChatContinuation"];
    let c = lc["continuations"].as_array()?.iter().find_map(|c| c.as_object()?.values().find(|d| d["continuation"].is_string()))?;
    let next = c["continuation"].as_str()?.to_string();
    let wait = c["timeoutMs"].as_u64().unwrap_or(5000);
    let mut msgs = Vec::new();
    for a in lc["actions"].as_array().into_iter().flatten() {
        let item = &a["addChatItemAction"]["item"];
        let Some(r) = item.get("liveChatTextMessageRenderer").or_else(|| item.get("liveChatPaidMessageRenderer")) else { continue };
        let mut text = runs(&r["message"]);
        if let Some(amount) = r["purchaseAmountText"]["simpleText"].as_str() {
            text = if text.is_empty() { amount.into() } else { format!("{amount} · {text}") };
        }
        if text.is_empty() {
            continue;
        }
        msgs.push(Msg { src: Src::YouTube, name: runs(&r["authorName"]), color: String::new(), text });
    }
    Some((msgs, next, wait))
}

/// Blocking HTTPS request with WinHTTP (10 s timeouts). Returns the body of a 2xx response.
fn fetch(url: &str, post: Option<&str>) -> io::Result<String> {
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR, w};
    let rest = url.strip_prefix("https://").ok_or(io::ErrorKind::InvalidInput)?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let err = || io::Error::last_os_error();
    unsafe {
        let ua = w!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36");
        let s = H(WinHttpOpen(ua, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if s.0.is_null() {
            return Err(err());
        }
        WinHttpSetTimeouts(s.0, 10_000, 10_000, 10_000, 10_000).map_err(io::Error::other)?;
        let c = H(WinHttpConnect(s.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if c.0.is_null() {
            return Err(err());
        }
        let verb = if post.is_some() { w!("POST") } else { w!("GET") };
        let r = H(WinHttpOpenRequest(c.0, verb, &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if r.0.is_null() {
            return Err(err());
        }
        // SOCS: skip the cookie-consent interstitial so the page itself comes back.
        let mut headers = String::from("Cookie: SOCS=CAI\r\nAccept-Language: en\r\n");
        if post.is_some() {
            headers += "Content-Type: application/json\r\n";
        }
        let headers: Vec<u16> = headers.encode_utf16().collect();
        let body = post.unwrap_or_default().as_bytes();
        let ptr = (!body.is_empty()).then_some(body.as_ptr() as *const core::ffi::c_void);
        WinHttpSendRequest(r.0, Some(&headers), ptr, body.len() as u32, body.len() as u32, 0).map_err(io::Error::other)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(io::Error::other)?;
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as _), &mut len, std::ptr::null_mut())
            .map_err(io::Error::other)?;
        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(r.0, &mut avail).map_err(io::Error::other)?;
            if avail == 0 {
                break;
            }
            let at = out.len();
            out.resize(at + avail as usize, 0);
            let mut got = 0u32;
            WinHttpReadData(r.0, out[at..].as_mut_ptr() as _, avail, &mut got).map_err(io::Error::other)?;
            out.truncate(at + got as usize);
            if out.len() > 8 << 20 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "response too large"));
            }
        }
        if !(200..300).contains(&status) {
            return Err(io::Error::other(format!("HTTP {status}")));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

/// One chat session; Ok(()) when the broadcast is not live or its chat ended.
fn session(link: &Link, t: &Target, out: &Sender) -> io::Result<()> {
    let video = match t {
        Target::Video(v) => v.clone(),
        Target::LivePage(url) => match live_video(&fetch(url, None)?) {
            Some(v) => v,
            None => return Ok(()),
        },
    };
    if link.stopped() {
        return Ok(());
    }
    let page = fetch(&format!("https://www.youtube.com/live_chat?is_popout=1&v={video}"), None)?;
    let Some((key, ver, mut cont)) = chat_page(&page) else { return Ok(()) };
    send_status(out, Src::YouTube, "live");
    let url = format!("https://www.youtube.com/youtubei/v1/live_chat/get_live_chat?key={key}&prettyPrint=false");
    loop {
        let body = json!({"context": {"client": {"clientName": "WEB", "clientVersion": ver}}, "continuation": cont}).to_string();
        let v: Value = serde_json::from_str(&fetch(&url, Some(&body))?).map_err(io::Error::other)?;
        let Some((msgs, next, wait)) = chat_response(&v) else { return Ok(()) };
        send_msgs(out, msgs);
        cont = next;
        if !link.sleep(Duration::from_millis(wait.clamp(1000, 10_000))) {
            return Ok(());
        }
    }
}

/// The polling thread: looks for a live broadcast every minute while there is none.
pub fn run(link: Link, t: Target, out: Sender) {
    let mut wait = 5;
    loop {
        let r = session(&link, &t, &out);
        if link.stopped() {
            return;
        }
        match r {
            Ok(()) => {
                send_status(&out, Src::YouTube, "offline");
                wait = 60;
            }
            Err(e) => {
                crate::log_info!("youtube chat: {e}");
                send_status(&out, Src::YouTube, "error");
                wait = (wait * 2).clamp(5, 120);
            }
        }
        if !link.sleep(Duration::from_secs(wait)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let live = |s: &str| Some(Target::LivePage(s.into()));
        let vid = |s: &str| Some(Target::Video(s.into()));
        assert_eq!(target("@Some.Name"), live("https://www.youtube.com/@Some.Name/live"));
        assert_eq!(target("https://www.youtube.com/@abc/streams"), live("https://www.youtube.com/@abc/live"));
        assert_eq!(target("UCabcdefghijklmnopqrstuv"), live("https://www.youtube.com/channel/UCabcdefghijklmnopqrstuv/live"));
        assert_eq!(target("youtube.com/channel/UCabcdefghijklmnopqrstuv"), live("https://www.youtube.com/channel/UCabcdefghijklmnopqrstuv/live"));
        assert_eq!(target("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1"), vid("dQw4w9WgXcQ"));
        assert_eq!(target("https://youtu.be/dQw4w9WgXcQ?si=x"), vid("dQw4w9WgXcQ"));
        assert_eq!(target("youtube.com/live/dQw4w9WgXcQ"), vid("dQw4w9WgXcQ"));
        assert_eq!(target("dQw4w9WgXcQ"), vid("dQw4w9WgXcQ"));
        assert_eq!(target("somehandle"), live("https://www.youtube.com/@somehandle/live"));
        assert_eq!(target(""), None);
        assert_eq!(target("not a channel"), None);
    }

    #[test]
    fn pages() {
        assert_eq!(live_video(r#"<html><link rel="canonical" href="https://www.youtube.com/watch?v=dQw4w9WgXcQ"></html>"#).as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(live_video(r#"<link rel="canonical" href="https://www.youtube.com/@abc">"#), None);
        let page = r#"ytcfg.set({"INNERTUBE_API_KEY":"KEY1","INNERTUBE_CONTEXT_CLIENT_VERSION":"2.2024"}); "continuation":"early"; window["ytInitialData"] = {"x":{"continuation":"C0NT"}}"#;
        assert_eq!(chat_page(page), Some(("KEY1".into(), "2.2024".into(), "C0NT".into())));
        assert_eq!(chat_page("nothing"), None);
    }

    #[test]
    fn chat_responses() {
        let v = json!({"continuationContents": {"liveChatContinuation": {
            "continuations": [{"timedContinuationData": {"continuation": "NEXT", "timeoutMs": 4200}}],
            "actions": [
                {"addChatItemAction": {"item": {"liveChatTextMessageRenderer": {
                    "authorName": {"simpleText": "Ann"},
                    "message": {"runs": [{"text": "hi "}, {"emoji": {"emojiId": "😀", "shortcuts": [":grinning:"]}}, {"emoji": {"emojiId": "UCx/abcdefgh", "shortcuts": [":custom:"], "isCustomEmoji": true}}]}}}}},
                {"addChatItemAction": {"item": {"liveChatPaidMessageRenderer": {
                    "authorName": {"simpleText": "Bo"}, "purchaseAmountText": {"simpleText": "$5.00"}}}}},
                {"addChatItemAction": {"item": {"liveChatViewerEngagementMessageRenderer": {}}}},
                {"markChatItemAsDeletedAction": {}}
            ]}}});
        let (msgs, next, wait) = chat_response(&v).unwrap();
        assert_eq!((next.as_str(), wait), ("NEXT", 4200));
        assert_eq!(msgs.len(), 2);
        assert_eq!((msgs[0].name.as_str(), msgs[0].text.as_str()), ("Ann", "hi 😀:custom:"));
        assert_eq!(msgs[1].text, "$5.00");
        let inv = json!({"continuationContents": {"liveChatContinuation": {"continuations": [{"invalidationContinuationData": {"continuation": "I"}}]}}});
        assert_eq!(chat_response(&inv).unwrap().1, "I");
        assert!(chat_response(&json!({"responseContext": {}})).is_none(), "ended chat");
    }
}
