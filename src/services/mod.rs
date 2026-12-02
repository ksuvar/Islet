//! Services: produce data and send `Event`s; never touch UI state. Register one with ONE line in `SERVICES`.
//!
//! Lifecycle is driven by settings: `Def::wanted(&Settings)` is evaluated on the UI thread at start-up and
//! after every `SettingsChanged`; a service starts when it turns true and stops when it turns false.
//!
//! Every service lives on ONE shared service thread (COM MTA, named "services"), created when the first
//! service starts and ended when the last one stops. Code outside reaches a running service with
//! [`call`] (a closure queued to that thread), so WinRT / COM callbacks never need a thread of their own:
//! they only queue a call.
//!
//! Thread budget (idle <= 8, ARCHITECTURE.md "Performance budget"):
//! - ours: the UI thread and the service thread. Nothing of ours waits in a blocking call: kernel waits
//!   (registry, directory changes, HTTP listening sockets, a styled shell host ending) share the one
//!   system wait thread (`wait.rs`), and HTTP connections get short-lived threads (`http.rs`).
//! - not ours but counted: the system wait thread, the COM / RPC threads that deliver WinRT (GSMTC) and
//!   Core Audio callbacks (system pools, they exit when idle). The hardware D3D11 device is created
//!   without driver worker threads (`gfx::Gpu::new`); WARP (CPU rendering, safe mode) keeps its own.
//! - while open only: the settings window's WebView2 host threads (released on close).

pub mod actions;
pub mod agents;
pub mod audio;
pub mod audio_out;
pub mod bluetooth;
pub mod capture;
pub mod chat;
pub mod controls;
pub mod downloads;
pub mod gaming;
pub mod hotkeys;
pub mod http;
pub mod lyrics;
pub mod media;
pub mod mic;
pub mod notifications;
pub mod obs;
#[cfg(feature = "phone")]
pub mod phone;
pub mod power_mode;
pub mod privacy;
pub mod styler;
pub mod update;
pub mod visualizer;
mod wait;
pub mod wallpaper;
pub mod ws;
pub mod xaml_attach;

use crate::event::Sender;
use crate::settings::Settings;
use std::any::Any;
use std::sync::{Arc, Mutex, mpsc};

/// A service object. It is created and used only on the service thread (it may hold COM objects).
pub trait Service: Any {
    /// Turned on (its `wanted` became true). Subscribe, bind devices, send the first state.
    fn start(&mut self, ctx: &ServiceCtx) -> windows::core::Result<()>;
    /// Turned off, or the app is quitting: drop subscriptions and devices here.
    fn stop(&mut self) {}
    /// Settings changed while running (`paths` as in `Event::SettingsChanged`, see `settings::touched`).
    fn settings_changed(&mut self, _ctx: &ServiceCtx, _paths: &[String]) {}
}

/// What a service gets: the event sender and a read-only snapshot of the settings.
pub struct ServiceCtx {
    pub out: Sender,
    pub settings: Arc<Settings>,
}

struct Def {
    id: &'static str,
    /// Evaluated on the UI thread; the service runs while this is true.
    wanted: fn(&Settings) -> bool,
    /// Called on the service thread.
    make: fn() -> Box<dyn Service>,
}

const SERVICES: &[Def] = &[
    // Now playing feeds the music tab and pill; the volume feeds the HUD and every volume slider.
    Def { id: "media", wanted: |_| true, make: || Box::<media::Media>::default() },
    Def { id: "audio", wanted: |_| true, make: || Box::<audio::Audio>::default() },
    Def { id: privacy::ID, wanted: |s| s.island.sensor_indicator || s.calls.call_timer || s.calls.call_tab, make: || Box::<privacy::Privacy>::default() },
    Def { id: mic::ID, wanted: |s| s.calls.mic_hud || s.calls.call_tab || s.calls.call_timer || !s.keys.mic_mute.is_empty(), make: || Box::<mic::Mic>::default() },
    Def { id: bluetooth::ID, wanted: |s| s.huds.bluetooth, make: || Box::<bluetooth::Bluetooth>::default() },
    Def { id: downloads::ID, wanted: |s| s.island.downloads, make: || Box::<downloads::Downloads>::default() },
    Def { id: "notifications", wanted: |s| s.panels.mirror_notifications || s.panels.notifications_tab, make: || Box::<notifications::Notifications>::default() },
    Def { id: "controls", wanted: |s| s.panels.controls_tab, make: || Box::<controls::Controls>::default() },
    // more services: one line each
];

type CallFn = Box<dyn FnOnce(&mut dyn Service) + Send>;

enum Msg {
    Start(&'static str),
    Stop(&'static str),
    Settings(Arc<Settings>, Vec<String>),
    Call(&'static str, CallFn),
}

/// The service thread's queue; `None` while no thread runs.
static HUB: Mutex<Option<mpsc::Sender<Msg>>> = Mutex::new(None);

fn hub() -> std::sync::MutexGuard<'static, Option<mpsc::Sender<Msg>>> {
    HUB.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on the service thread with service `id` if it is running (silently dropped otherwise).
/// Safe to call from any thread, including WinRT / COM callbacks.
pub fn call<T: Service>(id: &'static str, f: impl FnOnce(&mut T) + Send + 'static) {
    if let Some(tx) = hub().as_ref() {
        let f: CallFn = Box::new(move |s: &mut dyn Service| {
            if let Some(t) = (s as &mut dyn Any).downcast_mut::<T>() {
                f(t)
            }
        });
        let _ = tx.send(Msg::Call(id, f));
    }
}

/// UI-thread side: which services run, started/stopped from the settings.
#[derive(Default)]
pub struct Services {
    running: Vec<&'static str>,
    /// The service thread last started (joined on shutdown).
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Services {
    /// Starts/stops services so exactly the wanted ones run; forwards `paths` to the running ones.
    pub fn sync(&mut self, s: &Settings, out: &Sender, paths: &[String]) {
        http::configure(s, out);
        let snapshot = Arc::new(s.clone());
        let mut msgs = vec![Msg::Settings(snapshot.clone(), paths.to_vec())];
        for d in SERVICES {
            let want = (d.wanted)(s);
            let on = self.running.contains(&d.id);
            if want && !on {
                self.running.push(d.id);
                msgs.push(Msg::Start(d.id));
            } else if !want && on {
                self.running.retain(|x| *x != d.id);
                msgs.push(Msg::Stop(d.id));
            }
        }
        let mut g = hub();
        if g.is_none() {
            if self.running.is_empty() {
                return;
            }
            let (tx, rx) = mpsc::channel();
            let out = out.clone();
            let spawned = std::thread::Builder::new().name("services".into()).spawn(move || run(rx, ServiceCtx { out, settings: snapshot }));
            match spawned {
                Ok(h) => {
                    *g = Some(tx);
                    self.thread = Some(h);
                }
                Err(e) => {
                    crate::log_warn!("services: thread not started: {e}");
                    self.running.clear();
                    return;
                }
            }
        }
        if let Some(tx) = g.as_ref() {
            for m in msgs {
                let _ = tx.send(m);
            }
        }
    }

    /// Quitting: stop everything (subscriptions are removed on the service thread) and wait up to 2 s for
    /// the thread to finish, so process exit never cuts a COM / RPC call in half.
    pub fn shutdown(&mut self) {
        if let Some(tx) = hub().as_ref() {
            for id in self.running.drain(..) {
                let _ = tx.send(Msg::Stop(id));
            }
        }
        let Some(h) = self.thread.take() else { return };
        let t = std::time::Instant::now();
        while !h.is_finished() && t.elapsed() < std::time::Duration::from_secs(2) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if h.is_finished() {
            let _ = h.join();
        } else {
            crate::log_warn!("services: thread still busy at exit");
        }
    }
}

fn run(rx: mpsc::Receiver<Msg>, mut ctx: ServiceCtx) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let mut live: Vec<(&'static str, Box<dyn Service>)> = Vec::new();
    let mut next: Option<Msg> = None;
    loop {
        let msg = match next.take() {
            Some(m) => m,
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            },
        };
        match msg {
            Msg::Start(id) => {
                if live.iter().any(|(x, _)| *x == id) {
                    continue;
                }
                let Some(d) = SERVICES.iter().find(|d| d.id == id) else { continue };
                let mut s = (d.make)();
                match s.start(&ctx) {
                    Ok(()) => crate::log_info!("service {id} started"),
                    Err(e) => crate::log_warn!("service {id} failed to start: {e}"),
                }
                // Kept even after a failed start so `stop` still releases what was set up.
                live.push((id, s));
            }
            Msg::Stop(id) => {
                if let Some(i) = live.iter().position(|(x, _)| *x == id) {
                    let (_, mut s) = live.remove(i);
                    s.stop();
                    crate::log_info!("service {id} stopped");
                }
            }
            Msg::Settings(s, paths) => {
                ctx.settings = s;
                if !paths.is_empty() {
                    for (_, svc) in &mut live {
                        svc.settings_changed(&ctx, &paths);
                    }
                }
            }
            Msg::Call(id, f) => {
                if let Some((_, s)) = live.iter_mut().find(|(x, _)| *x == id) {
                    f(s.as_mut());
                }
            }
        }
        if live.is_empty() {
            // Last service gone: end the thread unless something was queued meanwhile. Senders hold the same
            // lock, so after `None` is stored the next `Services::sync` starts a fresh thread.
            let mut g = hub();
            match rx.try_recv() {
                Ok(m) => next = Some(m),
                Err(_) => {
                    *g = None;
                    break;
                }
            }
        }
    }
    unsafe { windows::Win32::System::Com::CoUninitialize() };
}
