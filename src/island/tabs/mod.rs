//! Card tabs. One file per tab; register it with ONE line in `all_tabs()` (order = tab bar order).
//! The island owns the tabs, lays out the tab bar and routes pointer/wheel/keys/drags/events to the active tab.
//!
//! Services the island gives a tab through `ctx.island`: `request_focus(true)` (keys reach `Tab::key`; only
//! for text fields / focused sliders, Esc closes the card), `hold_open(true)` (popups, dialogs),
//! `card_rect()` / `card_hwnd()` (anchor a `window::Window` popup with `window::popup_rect`), `drag_out(paths)`.
//! A press inside the card captures the pointer, so drags keep reporting `Move` outside the card.
//! When `size()` changes (call `ctx.request_frame()`), the card re-lays out, grows its surface and morphs to
//! it. One redraw: `ctx.request_frame()` (or return true from pointer/wheel/key/drag); continuous frames:
//! `animating()`. Draw controls with `gfx::controls` (Slider, Toggle, Button, Segmented, TextInput, Tooltip);
//! while a text field has focus, place the IME window with `ctx.island.ime_caret(field.caret_rect())`.

pub mod agents;
pub mod agents_usage;
pub mod calls;
pub mod camera;
pub mod clipboard;
pub mod controls;
#[cfg(feature = "phone")]
pub mod deck;
pub mod files;
pub mod launcher;
pub mod music;
pub mod notifications;
mod panel_kit;
pub mod update;
pub mod web;
pub mod widgets;

pub use super::dnd::{DragData, DragKind};
pub use crate::gfx::a11y::Access;
pub use crate::gfx::controls::{Pointer, PointerKind};
pub use crate::window::Key;

use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Rect};
use crate::settings::Settings;

pub fn all_tabs() -> Vec<Box<dyn Tab>> {
    vec![
        // Contract order (ARCHITECTURE.md, card tab bar); the camera mirror button sits at the end of the row.
        Box::new(music::Music::default()),
        Box::new(web::Web::default()),
        Box::new(notifications::Notifications::default()),
        Box::new(agents::AgentsTab::default()),
        Box::new(files::Files::default()),
        Box::new(clipboard::Clipboard::default()),
        Box::new(widgets::Widgets::default()),
        Box::new(controls::Controls::default()),
        Box::new(launcher::Launcher::default()),
        #[cfg(feature = "phone")]
        Box::new(deck::Deck::default()),
        Box::new(calls::Calls::default()),
        Box::new(camera::CameraTab::default()),
        Box::new(update::UpdateTab::default()),
        // more tabs: one line each
    ]
}

/// A drag over the card, in the same local DIPs as `Pointer`. `data` is what the drag carries.
#[allow(dead_code)] // read by tabs that accept drops (Files, ...)
pub struct Drag<'a> {
    pub kind: DragKind,
    pub x: f32,
    pub y: f32,
    pub data: &'a DragData,
}

#[allow(dead_code)] // title: tooltips are not wired yet
pub trait Tab {
    fn id(&self) -> &'static str;
    /// Segoe Fluent Icons glyph for the tab bar.
    fn icon(&self) -> char;
    /// i18n key of the tooltip/title.
    fn title(&self) -> &'static str;
    fn enabled(&self, _s: &Settings) -> bool {
        true
    }
    /// Content size in DIPs (without the tab bar); may change, the card morphs to it.
    fn size(&self) -> (f32, f32);
    /// Draws the content into `r` (local DIPs, origin = card top-left) with opacity `alpha`.
    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32);
    /// Optional full-card background (e.g. album colours) drawn under the tab bar; `card` is the card rect.
    fn draw_backdrop(&mut self, _c: &mut Canvas, _card: Rect, _alpha: f32) {}
    /// Return true when the tab needs a redraw (hover changed, value changed...).
    fn pointer(&mut self, _ctx: &mut Ctx, _p: Pointer) -> bool {
        false
    }
    /// Right click at local (x, y). Return true when the tab handled it (showed its own menu); otherwise
    /// the island shows its main menu.
    fn context(&mut self, _ctx: &mut Ctx, _x: f32, _y: f32) -> bool {
        false
    }
    /// Wheel in notches (+ = away from user, already reversed if the user asked). Return true if consumed;
    /// otherwise the island turns the volume.
    fn wheel(&mut self, _ctx: &mut Ctx, _d: f32) -> bool {
        false
    }
    /// Keys while the card has focus (see `request_focus`). Return true if consumed (Esc otherwise closes).
    fn key(&mut self, _ctx: &mut Ctx, _k: Key) -> bool {
        false
    }
    /// Files/text dragged over the card (Enter, Over..., then Drop or Leave). Return true to redraw.
    fn drag(&mut self, _ctx: &mut Ctx, _d: &Drag) -> bool {
        false
    }
    /// Every event the app dispatches (media, volume, settings, timers...).
    fn on_event(&mut self, _ctx: &mut Ctx, _ev: &Event) {}
    /// The tab became visible (card open on this tab) or hidden. Start/stop timers here.
    fn shown(&mut self, _ctx: &mut Ctx, _visible: bool) {}
    /// True while the tab needs continuous frames.
    fn animating(&self) -> bool {
        false
    }
    /// What has keyboard focus inside the tab, for screen readers (a control's `access()`); `None` = the
    /// card itself (named after `title()`).
    fn access(&self) -> Option<Access> {
        None
    }
}
