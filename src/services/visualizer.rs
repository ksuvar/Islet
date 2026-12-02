//! Live music visualizer for the resting pill: WASAPI loopback capture of the default render endpoint on a
//! short-lived thread, a 1024-point FFT every 512 samples, folded into `BANDS` log-spaced bands.
//!
//! Lifecycle (no idle work): the pill calls [`Vis::step`] whenever it draws. That marks the pill as seen and
//! starts the capture thread if music plays. The thread ends by itself when playback pauses (`step` with
//! `playing = false`) or when the pill has not been drawn for a second (card open, island hidden, another
//! activity on top), so nothing runs unless the bars are on screen. The UI side smooths the raw levels
//! with springs (fast attack, slower bouncy decay) and interpolates between FFT frames at the display rate.

use crate::gfx::anim::{Spring, SpringCfg};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub const BANDS: usize = 5;
/// Where paused bars settle.
pub const IDLE: f32 = 0.12;
const N: usize = 1024;
const HOP: usize = 512;
/// Band edges in Hz (log-spaced).
const EDGES: [f32; BANDS + 1] = [40.0, 150.0, 400.0, 1000.0, 2500.0, 8000.0];
/// The capture thread gives up when the pill was not drawn for this long.
const UNSEEN_MS: u64 = 1000;
/// After a failed start (no device, exclusive mode...), wait this long before trying again.
const RETRY_MS: u64 = 3000;
const ATTACK: SpringCfg = SpringCfg { stiffness: 1400.0, damping: 75.0 };
const DECAY: SpringCfg = SpringCfg { stiffness: 90.0, damping: 13.0 };

#[derive(Default)]
struct Shared {
    /// Latest band levels (0..1, f32 bits).
    levels: [AtomicU32; BANDS],
    want: AtomicBool,
    running: AtomicBool,
    /// `gfx::clock()` in ms when the pill last drew.
    seen: AtomicU64,
    /// No new capture before this (ms), set when one failed.
    retry_at: AtomicU64,
}

fn now_ms() -> u64 {
    (crate::gfx::clock() * 1000.0) as u64
}

/// UI-thread handle, shared (Rc) by the music tab and each pill it hands to the island.
pub struct Vis {
    shared: Arc<Shared>,
    bars: RefCell<[Spring; BANDS]>,
    last: Cell<f64>,
}

impl Default for Vis {
    fn default() -> Self {
        Self {
            shared: Arc::default(),
            bars: RefCell::new([Spring::new(IDLE, 0.002); BANDS]),
            last: Cell::new(0.0),
        }
    }
}

impl Vis {
    /// Called from the pill's draw at time `t` (seconds). Returns the bar heights (0..1).
    pub fn step(&self, t: f64, playing: bool) -> [f32; BANDS] {
        let s = &self.shared;
        let now = now_ms();
        s.seen.store(now, Ordering::Relaxed);
        s.want.store(playing, Ordering::Relaxed);
        if playing && !s.running.load(Ordering::Acquire) && now >= s.retry_at.load(Ordering::Relaxed) {
            self.start();
        }
        let dt = if self.last.get() <= 0.0 { 0.0 } else { (t - self.last.get()).clamp(0.0, 0.05) as f32 };
        self.last.set(t);
        let live = playing && s.running.load(Ordering::Relaxed);
        let mut bars = self.bars.borrow_mut();
        let mut out = [IDLE; BANDS];
        for (i, b) in bars.iter_mut().enumerate() {
            let target = if live { f32::from_bits(s.levels[i].load(Ordering::Relaxed)).clamp(IDLE, 1.0) } else { IDLE };
            b.set(target);
            b.step(dt, if target > b.value { ATTACK } else { DECAY });
            out[i] = b.value.clamp(0.0, 1.0);
        }
        out
    }

    /// The pill needs frames: live bars, or bars still settling.
    pub fn animating(&self, playing: bool) -> bool {
        // Not drawn lately (hidden, covered): let the frame loop rest; the next redraw restarts us.
        let recent = now_ms().saturating_sub(self.shared.seen.load(Ordering::Relaxed)) < UNSEEN_MS / 2;
        recent && (playing || !self.bars.borrow().iter().all(|b| b.settled()))
    }

    /// Asks the capture thread to end (track gone).
    pub fn stop(&self) {
        self.shared.want.store(false, Ordering::Relaxed);
    }

    fn start(&self) {
        let s = self.shared.clone();
        s.running.store(true, Ordering::Release);
        let spawned = std::thread::Builder::new().name("visualizer".into()).spawn(move || {
            if let Err(e) = capture(&s) {
                crate::log_warn!("visualizer: capture ended: {e}");
                s.retry_at.store(now_ms() + RETRY_MS, Ordering::Relaxed);
            }
            for l in &s.levels {
                l.store(0, Ordering::Relaxed);
            }
            s.running.store(false, Ordering::Release);
        });
        if spawned.is_err() {
            self.shared.running.store(false, Ordering::Release);
            self.shared.retry_at.store(now_ms() + RETRY_MS, Ordering::Relaxed);
        }
    }
}

fn capture(s: &Shared) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let r = (|| {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IAudioClient = en.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
            let fmt = client.GetMixFormat()?;
            let (rate, channels, bits, align) = ((*fmt).nSamplesPerSec, (*fmt).nChannels as usize, (*fmt).wBitsPerSample, (*fmt).nBlockAlign as usize);
            let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 2_000_000, 0, fmt, None);
            CoTaskMemFree(Some(fmt as _));
            init?;
            let event = CreateEventW(None, false, false, None)?;
            let res = (|| {
                client.SetEventHandle(event)?;
                let cap: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                let mut fft = Analyzer::new(rate as f32);
                // Timeout: older systems never signal loopback events, so read on a timer too.
                while s.want.load(Ordering::Relaxed) && now_ms().saturating_sub(s.seen.load(Ordering::Relaxed)) < UNSEEN_MS {
                    let _ = WaitForSingleObject(event, 50) == WAIT_OBJECT_0;
                    while cap.GetNextPacketSize()? > 0 {
                        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                        cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                        for f in 0..frames as usize {
                            let mono = if silent {
                                0.0
                            } else {
                                let p = data.add(f * align);
                                // shortcut: a 32-bit shared mix format is float in practice; 16-bit is PCM; others read as silence.
                                (0..channels)
                                    .map(|c| match bits {
                                        32 => *(p as *const f32).add(c),
                                        16 => *(p as *const i16).add(c) as f32 / 32768.0,
                                        _ => 0.0,
                                    })
                                    .sum::<f32>()
                                    / channels.max(1) as f32
                            };
                            if let Some(levels) = fft.push(mono) {
                                for (a, l) in s.levels.iter().zip(levels) {
                                    a.store(l.to_bits(), Ordering::Relaxed);
                                }
                            }
                        }
                        cap.ReleaseBuffer(frames)?;
                    }
                }
                client.Stop()
            })();
            let _ = CloseHandle(event);
            res
        })();
        CoUninitialize();
        r
    }
}

/// Sliding-window FFT analyser: feed samples, get band levels every `HOP` samples. No allocation after `new`.
pub struct Analyzer {
    rate: f32,
    ring: Vec<f32>,
    pos: usize,
    fresh: usize,
    window: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Analyzer {
    pub fn new(rate: f32) -> Self {
        let window = (0..N).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos()).collect();
        Self { rate, ring: vec![0.0; N], pos: 0, fresh: 0, window, re: vec![0.0; N], im: vec![0.0; N] }
    }

    pub fn push(&mut self, x: f32) -> Option<[f32; BANDS]> {
        self.ring[self.pos] = x;
        self.pos = (self.pos + 1) % N;
        self.fresh += 1;
        if self.fresh < HOP {
            return None;
        }
        self.fresh = 0;
        for i in 0..N {
            self.re[i] = self.ring[(self.pos + i) % N] * self.window[i];
            self.im[i] = 0.0;
        }
        fft(&mut self.re, &mut self.im);
        Some(bands(&self.re, &self.im, self.rate))
    }
}

/// In-place iterative radix-2 FFT; `re.len()` must be a power of two.
pub fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -std::f32::consts::TAU / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = ((ang * k as f32).cos(), (ang * k as f32).sin());
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len <<= 1;
    }
}

/// Peak magnitude per band in dB, mapped -54..0 dBFS -> 0..1 (a full-scale sine reads ~1). Higher bands get
/// a small lift because music has less energy there.
pub fn bands(re: &[f32], im: &[f32], rate: f32) -> [f32; BANDS] {
    let n = re.len();
    let full = n as f32 / 4.0; // Hann-windowed full-scale sine
    let bin_hz = rate / n as f32;
    let mut out = [0.0; BANDS];
    for (b, o) in out.iter_mut().enumerate() {
        let lo = ((EDGES[b] / bin_hz) as usize).max(1);
        let hi = ((EDGES[b + 1] / bin_hz) as usize).clamp(lo + 1, n / 2);
        let peak = (lo..hi).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt()).fold(0.0f32, f32::max);
        let db = 20.0 * (peak / full + 1e-9).log10() + 3.0 * b as f32;
        *o = ((db + 54.0) / 54.0).clamp(0.0, 1.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_finds_a_sine() {
        let mut re: Vec<f32> = (0..64).map(|i| (std::f32::consts::TAU * 5.0 * i as f32 / 64.0).sin()).collect();
        let mut im = vec![0.0; 64];
        fft(&mut re, &mut im);
        let mag: Vec<f32> = (0..32).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt()).collect();
        let peak = (0..32).max_by(|a, b| mag[*a].total_cmp(&mag[*b])).unwrap();
        assert_eq!(peak, 5);
        assert!((mag[5] - 32.0).abs() < 0.01);
    }

    #[test]
    fn bands_light_up_where_the_tone_is() {
        let rate = 48000.0;
        let mut a = Analyzer::new(rate);
        let mut last = None;
        for i in 0..N * 2 {
            // 600 Hz sits in band 2 (400..1000 Hz).
            if let Some(l) = a.push((std::f32::consts::TAU * 600.0 * i as f32 / rate).sin()) {
                last = Some(l);
            }
        }
        let l = last.unwrap();
        assert!(l[2] > 0.9, "{l:?}");
        assert!(l[0] < 0.6 && l[4] < 0.6, "{l:?}");
        // Silence reads as zero.
        let mut a = Analyzer::new(rate);
        let quiet = (0..HOP).find_map(|_| a.push(0.0)).unwrap();
        assert!(quiet.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn bars_rise_fast_and_fall_slowly() {
        let mut b = Spring::new(IDLE, 0.002);
        b.set(1.0);
        for _ in 0..3 {
            b.step(1.0 / 60.0, ATTACK);
        }
        assert!(b.value > 0.6, "attack too slow: {}", b.value);
        while b.step(1.0 / 60.0, ATTACK) {}
        b.set(IDLE);
        b.step(1.0 / 60.0, DECAY);
        assert!(b.value > 0.9, "decay too fast: {}", b.value);
    }
}

/// Release opt-level check (Cargo.toml uses "s"): run with an optimized test profile and `--ignored
/// --nocapture` at opt-level 3 and "s" and compare. Measured: FFT equal or faster at "s", a spring step
/// about 12 ns either way.
#[cfg(test)]
mod opt_level_bench {
    #[test]
    #[ignore]
    fn frame_math() {
        use std::hint::black_box;
        let t = std::time::Instant::now();
        let mut a = super::Analyzer::new(48000.0);
        let mut acc = 0.0f32;
        for i in 0..48000 * 20 {
            if let Some(b) = a.push(black_box((i as f32 * 0.05).sin())) {
                acc += b[0];
            }
        }
        let fft = t.elapsed();
        let t = std::time::Instant::now();
        let cfg = crate::gfx::anim::SpringCfg::critical(300.0);
        let mut s = crate::gfx::anim::Spring::new(0.0, 0.25);
        for i in 0..2_000_000 {
            s.set(black_box((i % 2) as f32 * 100.0));
            s.step(black_box(1.0 / 144.0), cfg);
        }
        let spring = t.elapsed();
        println!("BENCH fft20s={:?} spring2M={:?} {}", fft, spring, acc + s.value);
    }
}
