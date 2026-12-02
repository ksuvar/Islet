//! Ping: ICMP echo (IcmpSendEcho2, synchronous, on a short-lived job thread) to `widgets.ping_host`.
//! Every 10 s while visible it sends a burst of 5 echoes and shows the average round trip, jitter (mean
//! difference between consecutive replies) and loss, plus the recent history.

use super::Widget;
use super::kit::{self, Job, PAD, Refresh};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::touched;
use std::collections::VecDeque;
use std::time::Duration;

const TAG: &str = "wb.ping";
const BURST: usize = 5;
const HISTORY: usize = 24;

#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub avg: f64,
    pub jitter: f64,
    /// Percent.
    pub loss: f64,
}

/// Round trips in ms (`None` = lost) -> stats; `None` when every echo was lost.
pub fn stats(rtts: &[Option<u32>]) -> Option<Stats> {
    let got: Vec<f64> = rtts.iter().flatten().map(|&r| r as f64).collect();
    if got.is_empty() {
        return None;
    }
    let avg = got.iter().sum::<f64>() / got.len() as f64;
    let jitter = if got.len() > 1 { got.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (got.len() - 1) as f64 } else { 0.0 };
    let loss = (rtts.len() - got.len()) as f64 / rtts.len() as f64 * 100.0;
    Some(Stats { avg, jitter, loss })
}

/// One burst to `host` (blocking). Err = the name did not resolve to IPv4.
fn burst(host: &str) -> Result<Vec<Option<u32>>, String> {
    use std::net::ToSocketAddrs;
    use windows::Win32::NetworkManagement::IpHelper::*;
    let ip = (host, 0)
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.find_map(|s| if let std::net::SocketAddr::V4(v4) = s { Some(*v4.ip()) } else { None }))
        .ok_or_else(|| t("wb.ping.timeout").to_string())?;
    let dest = u32::from_ne_bytes(ip.octets()); // IPAddr is in network byte order
    let mut out = Vec::with_capacity(BURST);
    unsafe {
        let h = IcmpCreateFile().map_err(|e| e.message())?;
        let data = *b"islet-ping-32-bytes-of-payload!!";
        let mut reply = [0u64; 16]; // ICMP_ECHO_REPLY + payload + 8 bytes for an ICMP error
        for i in 0..BURST {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            let n = IcmpSendEcho2(
                h,
                None,
                None,
                None,
                dest,
                data.as_ptr() as _,
                data.len() as u16,
                None,
                reply.as_mut_ptr() as _,
                std::mem::size_of_val(&reply) as u32,
                1000,
            );
            let r = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
            out.push((n > 0 && r.Status == 0).then_some(r.RoundTripTime));
        }
        let _ = IcmpCloseHandle(h);
    }
    Ok(out)
}

pub struct Ping {
    host: String,
    last: Option<Result<Vec<Option<u32>>, String>>,
    /// Average per burst (`None` = all lost), newest last.
    history: VecDeque<Option<f64>>,
    job: Job<Result<Vec<Option<u32>>, String>>,
    refresh: Refresh,
}

impl Default for Ping {
    fn default() -> Self {
        Self { host: String::new(), last: None, history: VecDeque::new(), job: Job::default(), refresh: Refresh::new(TAG, Duration::from_secs(10)) }
    }
}

impl Ping {
    fn fetch(&mut self, ctx: &Ctx) {
        let host = self.host.trim().to_string();
        if !host.is_empty() {
            self.job.run(ctx, TAG, move || burst(&host));
        }
    }
}

impl Widget for Ping {
    fn id(&self) -> &'static str {
        "ping"
    }
    fn name(&self) -> &'static str {
        "wb.ping"
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.host = ctx.settings().widgets.ping_host.clone();
        if self.refresh.shown(ctx, visible) {
            self.fetch(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Some(res) = self.job.take(ev, TAG) {
            if let Ok(r) = &res {
                self.history.push_back(stats(r).map(|s| s.avg));
                if self.history.len() > HISTORY {
                    self.history.pop_front();
                }
            }
            self.last = Some(res);
            self.refresh.mark();
            ctx.request_frame();
        }
        if self.refresh.fired(ev) {
            self.fetch(ctx);
        }
        if let Event::SettingsChanged(p) = ev
            && touched(p, "widgets.ping_host")
            && ctx.settings().widgets.ping_host != self.host
        {
            self.host = ctx.settings().widgets.ping_host.clone();
            self.last = None;
            self.history.clear();
            if self.refresh.visible {
                self.fetch(ctx);
            }
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        kit::caption(c, r, &format!("{} · {}", t("wb.ping"), self.host.trim()), alpha);
        let w = r.w - 2.0 * PAD;
        let s = match &self.last {
            None => return kit::status(c, r, t("wb.loading"), alpha),
            Some(Err(e)) => return kit::status(c, r, e, alpha),
            Some(Ok(rtts)) => stats(rtts),
        };
        let Some(s) = s else {
            c.text(t("wb.ping.timeout"), Rect::new(r.x + PAD, r.y + 26.0, w, 40.0), Font::display(22.0), kit::level_color(1.0).alpha(alpha));
            return;
        };
        let col = kit::level_color(((s.avg - 30.0) / 170.0).clamp(0.0, 1.0) as f32);
        c.text(&format!("{:.0} ms", s.avg), Rect::new(r.x + PAD, r.y + 26.0, w, 40.0), Font::display(28.0), c.pal.fg.alpha(alpha));
        c.fill_circle(r.r() - PAD - 5.0, r.y + 46.0, 5.0, col.alpha(alpha));
        let line = format!("{} {:.1} ms · {} {:.0}%", t("wb.ping.jitter"), s.jitter, t("wb.ping.loss"), s.loss);
        c.text(&line, Rect::new(r.x + PAD, r.y + 66.0, w, 16.0), Font::ui(11.0), c.pal.fg2.alpha(alpha));
        // History: one bar per burst, scaled to the worst one shown (lost = full-height red).
        let max = self.history.iter().flatten().fold(1.0f64, |m, v| m.max(*v));
        let bw = w / HISTORY as f32;
        let base = r.b() - PAD;
        for (i, v) in self.history.iter().enumerate() {
            let x = r.x + PAD + (HISTORY - self.history.len() + i) as f32 * bw;
            let (h, col) = match v {
                Some(v) => ((*v / max) as f32 * 18.0 + 2.0, c.pal.accent),
                None => (20.0, kit::level_color(1.0)),
            };
            c.fill_rrect(Rect::new(x + 1.0, base - h, bw - 2.0, h), 1.5, col.alpha(alpha * 0.8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_stats() {
        let s = stats(&[Some(10), Some(14), None, Some(12), Some(12)]).unwrap();
        assert_eq!(s.avg, 12.0);
        assert!((s.jitter - (4.0 + 2.0 + 0.0) / 3.0).abs() < 1e-9);
        assert_eq!(s.loss, 20.0);
        assert_eq!(stats(&[None, None]), None);
        assert_eq!(stats(&[Some(5)]), Some(Stats { avg: 5.0, jitter: 0.0, loss: 0.0 }));
    }
}
