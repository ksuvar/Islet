//! Launcher tab: three capture chips (screenshot, snip, record/stop) and six app slots. An empty slot (or
//! any slot in edit mode) opens the app picker: the Start-menu apps (`capture::apps`, listed on a worker
//! thread when the picker opens) with a filter field. Dropping a file on a slot puts it there; dropping it
//! elsewhere shows its media info. Slots launch with a click or `Action::Launcher(n)` hotkeys.

use super::{Drag, DragKind, Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Action, Event};
use crate::gfx::a11y::{Access, Role};
use crate::gfx::controls::{Change, TextInput, Tooltip};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::services::capture::{self, apps, tools};
use crate::settings::{Settings, touched};
use crate::window::Key;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};

const W: f32 = 520.0;
const H: f32 = 132.0;
const PICK_H: f32 = 300.0;
const ROW: f32 = 32.0;
const SLOTS: usize = 6;
const TILE: f32 = 46.0;
/// Icon size in DIPs (fetched at 2x for crisp high-DPI drawing).
const ICON: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Chip(usize),
    Slot(usize),
    Edit,
    Back,
    Row(usize),
}

/// Bitmaps per target, re-made when the GPU generation changes. `None` = the shell had no icon.
#[derive(Default)]
struct Icons(HashMap<String, (u32, Option<ID2D1Bitmap1>)>);

impl Icons {
    fn get(&mut self, c: &Canvas, target: &str) -> Option<ID2D1Bitmap1> {
        let generation = c.gpu.generation;
        if !self.0.get(target).is_some_and(|e| e.0 == generation) {
            let bmp = apps::icon(target, (ICON * 2.0) as i32).and_then(|(w, h, px)| c.bitmap_from_bgra(w, h, &px));
            self.0.insert(target.to_string(), (generation, bmp));
        }
        self.0.get(target).and_then(|e| e.1.clone())
    }
}

/// Picker rows matching `filter` (case-insensitive, every word must appear).
fn matches(apps: &[(String, String)], filter: &str) -> Vec<usize> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    apps.iter().enumerate().filter(|(_, a)| words.iter().all(|w| a.0.to_lowercase().contains(w.as_str()))).map(|(i, _)| i).collect()
}

/// Scroll offset that keeps row `sel` visible in a list `view` tall.
fn scroll_to(scroll: f32, sel: usize, view: f32) -> f32 {
    let top = sel as f32 * ROW;
    if top < scroll {
        top
    } else if top + ROW > scroll + view {
        top + ROW - view
    } else {
        scroll
    }
}

pub struct Launcher {
    slots: Vec<String>,
    names: HashMap<String, String>,
    icons: Icons,
    edit: bool,
    /// Picking an app for slot N.
    picking: Option<usize>,
    apps: Option<Vec<(String, String)>>,
    shown_rows: Vec<usize>,
    filter: TextInput,
    scroll: f32,
    sel: usize,
    hover: Option<Hit>,
    /// Slot under a drag.
    drop_slot: Option<usize>,
    recording: Option<Instant>,
    visible: bool,
    r: Rect,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            slots: vec![String::new(); SLOTS],
            names: HashMap::new(),
            icons: Icons::default(),
            edit: false,
            picking: None,
            apps: None,
            shown_rows: Vec::new(),
            filter: TextInput::new(t("launcher.search"), ""),
            scroll: 0.0,
            sel: 0,
            hover: None,
            drop_slot: None,
            recording: None,
            visible: false,
            r: Rect::new(0.0, 0.0, W, H),
        }
    }
}

impl Launcher {
    fn read_slots(&mut self, s: &Settings) {
        self.slots = s.panels.launcher_slots.clone();
        self.slots.resize(SLOTS, String::new());
    }

    fn chip_rects(&self) -> [Rect; 3] {
        let (gap, w) = (10.0, (W - 40.0 - 20.0) / 3.0);
        std::array::from_fn(|i| Rect::new(self.r.x + 20.0 + i as f32 * (w + gap), self.r.y + 4.0, w, 52.0))
    }

    fn slot_rects(&self) -> [Rect; SLOTS] {
        let gap = 12.0;
        let total = SLOTS as f32 * TILE + (SLOTS - 1) as f32 * gap;
        let x0 = self.r.x + (W - total) / 2.0;
        std::array::from_fn(|i| Rect::new(x0 + i as f32 * (TILE + gap), self.r.y + 72.0, TILE, TILE))
    }

    fn edit_rect(&self) -> Rect {
        Rect::new(self.r.x + W - 20.0 - 32.0, self.r.y + 72.0 + (TILE - 32.0) / 2.0, 32.0, 32.0)
    }

    fn back_rect(&self) -> Rect {
        Rect::new(self.r.x + 16.0, self.r.y + 4.0, 32.0, 32.0)
    }

    fn list_rect(&self) -> Rect {
        Rect::new(self.r.x + 16.0, self.r.y + 46.0, W - 32.0, PICK_H - 52.0)
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if self.picking.is_some() {
            if self.back_rect().contains(x, y) {
                return Some(Hit::Back);
            }
            let l = self.list_rect();
            if l.contains(x, y) {
                let i = ((y - l.y + self.scroll) / ROW) as usize;
                return (i < self.shown_rows.len() + 1).then_some(Hit::Row(i));
            }
            return None;
        }
        if let Some(i) = self.chip_rects().iter().position(|r| r.contains(x, y)) {
            return Some(Hit::Chip(i));
        }
        if let Some(i) = self.slot_rects().iter().position(|r| r.contains(x, y)) {
            return Some(Hit::Slot(i));
        }
        self.edit_rect().contains(x, y).then_some(Hit::Edit)
    }

    fn name(&mut self, target: &str) -> String {
        if !self.names.contains_key(target) {
            let n = apps::display_name(target).unwrap_or_else(|| target.rsplit(['\\', '/']).next().unwrap_or(target).to_string());
            self.names.insert(target.to_string(), n);
        }
        self.names[target].clone()
    }

    fn open_picker(&mut self, ctx: &mut Ctx, slot: usize) {
        self.picking = Some(slot);
        self.filter.text.clear();
        self.filter.focused = true;
        (self.scroll, self.sel) = (0.0, 0);
        if self.apps.is_none() {
            apps::list(ctx.sender.clone());
        }
        self.refilter();
        ctx.island.request_focus(true);
        ctx.request_frame();
    }

    fn close_picker(&mut self, ctx: &mut Ctx) {
        if self.picking.take().is_some() {
            self.filter.focused = false;
            ctx.island.request_focus(false);
            ctx.request_frame();
        }
    }

    fn refilter(&mut self) {
        self.shown_rows = self.apps.as_deref().map(|a| matches(a, &self.filter.text)).unwrap_or_default();
        self.sel = self.sel.min(self.shown_rows.len());
        self.scroll = scroll_to(self.scroll, self.sel, self.list_rect().h).min(self.max_scroll());
    }

    fn max_scroll(&self) -> f32 {
        ((self.shown_rows.len() + 1) as f32 * ROW - self.list_rect().h).max(0.0)
    }

    /// Row 0 = "Empty slot", then the filtered apps.
    fn choose(&mut self, ctx: &mut Ctx, row: usize) {
        let Some(slot) = self.picking else { return };
        let target = match row {
            0 => String::new(),
            n => match (self.apps.as_ref(), self.shown_rows.get(n - 1)) {
                (Some(a), Some(&i)) => a[i].1.clone(),
                _ => return,
            },
        };
        self.set_slot(ctx, slot, target);
        self.close_picker(ctx);
    }

    fn set_slot(&mut self, ctx: &mut Ctx, slot: usize, target: String) {
        self.slots[slot] = target.clone();
        ctx.update_settings("panels.launcher_slots", |s| {
            s.panels.launcher_slots.resize(SLOTS, String::new());
            s.panels.launcher_slots[slot] = target;
        });
        ctx.request_frame();
    }

    fn click(&mut self, ctx: &mut Ctx, h: Hit) {
        match h {
            Hit::Chip(0) => ctx.emit(Event::Action(Action::Screenshot)),
            Hit::Chip(1) => ctx.emit(Event::Action(Action::Ipc("capture.snip".into(), Value::Null))),
            Hit::Chip(_) => ctx.emit(Event::Action(Action::ScreenRecord)),
            Hit::Slot(i) if self.edit || self.slots[i].is_empty() => self.open_picker(ctx, i),
            Hit::Slot(i) => {
                apps::launch(&self.slots[i]);
                ctx.island.close();
            }
            Hit::Edit => {
                self.edit = !self.edit;
                ctx.request_frame();
            }
            Hit::Back => self.close_picker(ctx),
            Hit::Row(r) => self.choose(ctx, r),
        }
    }

    fn draw_tile(&mut self, c: &mut Canvas, r: Rect, a: f32, i: usize) {
        let p = c.pal;
        let hot = self.hover == Some(Hit::Slot(i)) || self.drop_slot == Some(i);
        let fill = if hot { p.control.alpha(a * 1.6) } else { p.control.alpha(a) };
        if p.oled {
            c.stroke_rrect(r.inset(0.5, 0.5), 10.0, if hot { p.fg3 } else { p.hairline }.alpha(a), 1.0);
        } else {
            c.fill_rrect(r, 10.0, fill);
        }
        if self.edit || self.drop_slot == Some(i) {
            c.stroke_rrect(r.inset(-1.5, -1.5), 11.5, p.accent.alpha(a), 1.5);
        }
        let target = self.slots[i].clone();
        if target.is_empty() {
            c.icon('\u{E710}', r, 14.0, p.fg3.alpha(a));
            return;
        }
        match self.icons.get(c, &target) {
            Some(b) => c.image(&b, r.center_square(ICON), 0.0, a),
            None => c.icon('\u{E8A5}', r, 18.0, p.fg2.alpha(a)),
        }
    }

    fn draw_normal(&mut self, c: &mut Canvas, a: f32) {
        let p = c.pal;
        let labels = [
            ('\u{E722}', t("launcher.screenshot").to_string()),
            ('\u{E7A8}', t("launcher.snip").to_string()),
            match self.recording {
                Some(s) => ('\u{E71A}', format!("{} {}", t("launcher.stop"), capture::clock(s.elapsed().as_secs()))),
                None => ('\u{E7C8}', t("launcher.record").to_string()),
            },
        ];
        for (i, (r, (glyph, label))) in self.chip_rects().into_iter().zip(labels).enumerate() {
            let hot = self.hover == Some(Hit::Chip(i));
            if p.oled {
                c.stroke_rrect(r.inset(0.5, 0.5), 8.0, if hot { p.fg3 } else { p.hairline }.alpha(a), 1.0);
            } else {
                c.fill_rrect(r, 8.0, p.control.alpha(a * if hot { 1.6 } else { 1.0 }));
            }
            let ink = if i == 2 && self.recording.is_some() { Color::rgb(0xFF453A) } else { p.fg };
            c.icon(glyph, Rect::new(r.x + 12.0, r.y, 24.0, r.h), 16.0, ink.alpha(a));
            c.text(&label, Rect::new(r.x + 42.0, r.y, r.w - 50.0, r.h), Font::ui(13.0), p.fg.alpha(a));
        }
        for (i, r) in self.slot_rects().into_iter().enumerate() {
            self.draw_tile(c, r, a, i);
        }
        let er = self.edit_rect();
        if self.edit || self.hover == Some(Hit::Edit) {
            c.fill_circle(er.cx(), er.cy(), er.w / 2.0, if self.edit { p.accent.alpha(a * 0.35) } else { p.control.alpha(a) });
        }
        c.icon(if self.edit { '\u{E73E}' } else { '\u{E70F}' }, er, 14.0, p.fg2.alpha(a));
        // Name of the hovered app.
        if let Some(Hit::Slot(i)) = self.hover
            && !self.slots[i].is_empty()
        {
            let target = self.slots[i].clone();
            let name = self.name(&target);
            Tooltip::draw(c, self.slot_rects()[i], &name, a);
        }
    }

    fn draw_picker(&mut self, c: &mut Canvas, a: f32) {
        let p = c.pal;
        let br = self.back_rect();
        if self.hover == Some(Hit::Back) {
            c.fill_circle(br.cx(), br.cy(), br.w / 2.0, p.control.alpha(a));
        }
        c.icon('\u{E72B}', br, 14.0, p.fg.alpha(a));
        c.text(t("launcher.pick_title"), Rect::new(br.r() + 8.0, br.y, 180.0, br.h), Font::ui(14.0).semibold(), p.fg.alpha(a));
        self.filter.placeholder = t("launcher.search").to_string();
        let fr = Rect::new(self.r.x + W - 16.0 - 220.0, br.y, 220.0, 32.0);
        self.filter.draw(c, fr, a);
        let l = self.list_rect();
        let Some(clip) = c.island_geometry(l, 0.0, false, 0.0, crate::gfx::draw::Edge::Top) else { return };
        let first = (self.scroll / ROW) as usize;
        let last = (((self.scroll + l.h) / ROW).ceil() as usize).min(self.shown_rows.len() + 1);
        let loading = self.apps.is_none();
        // Collect what to draw first (icons need `&mut self`).
        let rows: Vec<(usize, String, String)> = (first..last)
            .map(|row| match row {
                0 => (row, t("launcher.empty_slot").to_string(), String::new()),
                n => {
                    let i = self.shown_rows[n - 1];
                    let (name, target) = &self.apps.as_ref().expect("rows exist only with apps")[i];
                    (row, name.clone(), target.clone())
                }
            })
            .collect();
        let icons: Vec<Option<ID2D1Bitmap1>> = rows.iter().map(|(_, _, tg)| if tg.is_empty() { None } else { self.icons.get(c, tg) }).collect();
        let (scroll, sel, hover) = (self.scroll, self.sel, self.hover);
        c.clip(&clip, 1.0, |c| {
            for ((row, name, target), icon) in rows.iter().zip(icons) {
                let rr = Rect::new(l.x, l.y + *row as f32 * ROW - scroll, l.w, ROW);
                if *row == sel || hover == Some(Hit::Row(*row)) {
                    c.fill_rrect(rr.inset(0.0, 1.0), 4.0, p.control.alpha(a * if *row == sel { 1.6 } else { 1.0 }));
                }
                let ir = Rect::new(rr.x + 8.0, rr.y, 24.0, rr.h).center_square(20.0);
                match icon {
                    Some(b) => c.image(&b, ir, 0.0, a),
                    None if target.is_empty() => c.icon('\u{E74D}', ir, 13.0, p.fg2.alpha(a)),
                    None => c.icon('\u{E8A5}', ir, 13.0, p.fg2.alpha(a)),
                }
                c.text(name, Rect::new(rr.x + 40.0, rr.y, rr.w - 48.0, rr.h), Font::ui(13.0), p.fg.alpha(a));
            }
        });
        if loading {
            c.text(t("launcher.loading"), Rect::new(l.x + 40.0, l.y + ROW, l.w, ROW), Font::ui(13.0), p.fg3.alpha(a));
        } else if self.shown_rows.is_empty() {
            c.text(t("launcher.no_apps"), Rect::new(l.x + 40.0, l.y + ROW, l.w, ROW), Font::ui(13.0), p.fg3.alpha(a));
        }
    }
}

impl Tab for Launcher {
    fn id(&self) -> &'static str {
        "launcher"
    }
    fn icon(&self) -> char {
        '\u{E8A9}'
    }
    fn title(&self) -> &'static str {
        "tab.launcher"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.launcher_tab
    }
    fn size(&self) -> (f32, f32) {
        (W, if self.picking.is_some() { PICK_H } else { H })
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom("capture.apps", Value::Array(list)) => {
                let apps: Vec<(String, String)> = list.iter().filter_map(|v| Some((v[0].as_str()?.to_string(), v[1].as_str()?.to_string()))).collect();
                self.apps = Some(apps);
                self.refilter();
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::Custom("capture.rec_state", Value::Bool(on)) => {
                self.recording = on.then(Instant::now);
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::SettingsChanged(p) if touched(p, "panels.launcher_slots") => {
                self.read_slots(ctx.settings());
                if self.visible {
                    ctx.request_frame();
                }
            }
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            self.read_slots(ctx.settings());
        } else {
            self.close_picker(ctx);
            self.edit = false;
            self.hover = None;
            // Release what is not on screen: the app list and every icon but the slots'.
            self.apps = None;
            self.shown_rows.clear();
            let keep = self.slots.clone();
            self.icons.0.retain(|k, _| keep.contains(k));
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        if self.picking.is_some() { self.draw_picker(c, a) } else { self.draw_normal(c, a) }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        if self.picking.is_some() {
            let ch = self.filter.pointer(p);
            if ch.redraw() {
                ctx.island.request_focus(self.filter.focused);
                redraw = true;
            }
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.hit(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        if p.kind == PointerKind::Up
            && let Some(h) = hit
        {
            self.click(ctx, h);
            redraw = true;
        }
        redraw
    }

    fn wheel(&mut self, _ctx: &mut Ctx, d: f32) -> bool {
        if self.picking.is_none() {
            return false;
        }
        self.scroll = (self.scroll - d * ROW * 3.0).clamp(0.0, self.max_scroll());
        true
    }

    fn key(&mut self, ctx: &mut Ctx, k: Key) -> bool {
        if self.picking.is_none() {
            return false;
        }
        if k.ch == '\0' {
            let n = self.shown_rows.len() + 1;
            match k.vk {
                v if v == VK_ESCAPE.0 => {
                    self.close_picker(ctx);
                    return true;
                }
                v if v == VK_DOWN.0 => self.sel = (self.sel + 1).min(n - 1),
                v if v == VK_UP.0 => self.sel = self.sel.saturating_sub(1),
                v if v == VK_RETURN.0 => {
                    self.choose(ctx, self.sel);
                    return true;
                }
                _ => {}
            }
            self.scroll = scroll_to(self.scroll, self.sel, self.list_rect().h);
        }
        if let Change::Value(_) = self.filter.key(k) {
            self.sel = if self.filter.text.is_empty() { 0 } else { 1 };
            self.refilter();
        }
        ctx.island.ime_caret(self.filter.caret_rect());
        true
    }

    fn drag(&mut self, ctx: &mut Ctx, d: &Drag) -> bool {
        if self.picking.is_some() {
            return false;
        }
        let over = self.slot_rects().iter().position(|r| r.contains(d.x, d.y));
        match d.kind {
            DragKind::Enter | DragKind::Over => {
                let slot = if d.data.offers_files { over } else { None };
                let changed = slot != self.drop_slot;
                self.drop_slot = slot;
                changed
            }
            DragKind::Leave => self.drop_slot.take().is_some(),
            DragKind::Drop => {
                self.drop_slot = None;
                match (over, d.data.files.first()) {
                    (Some(i), Some(f)) => self.set_slot(ctx, i, f.to_string_lossy().into_owned()),
                    (None, _) if ctx.settings().tools.media_info_on_drop => {
                        for f in d.data.files.iter().filter(|f| f.is_file()) {
                            tools::media_info(f.clone(), ctx.sender.clone());
                        }
                    }
                    _ => {}
                }
                true
            }
        }
    }

    fn access(&self) -> Option<Access> {
        if self.picking.is_some() && self.filter.focused {
            return Some(self.filter.access());
        }
        let label = match self.hover? {
            Hit::Chip(0) => t("launcher.screenshot").to_string(),
            Hit::Chip(1) => t("launcher.snip").to_string(),
            Hit::Chip(_) => t(if self.recording.is_some() { "launcher.stop" } else { "launcher.record" }).to_string(),
            Hit::Slot(i) => self.names.get(&self.slots[i]).cloned().unwrap_or_else(|| t("launcher.add").to_string()),
            Hit::Edit => t("launcher.edit").to_string(),
            Hit::Back => t("launcher.back").to_string(),
            Hit::Row(_) => return None,
        };
        Some(Access { name: label, role: Role::Button, value: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_matches_every_word() {
        let apps = vec![("Paint".to_string(), "a".to_string()), ("Visual Studio Code".to_string(), "b".to_string()), ("Snipping Tool".to_string(), "c".to_string())];
        assert_eq!(matches(&apps, ""), vec![0, 1, 2]);
        assert_eq!(matches(&apps, "co vis"), vec![1]);
        assert_eq!(matches(&apps, "TOOL"), vec![2]);
        assert!(matches(&apps, "zzz").is_empty());
    }

    #[test]
    fn scroll_keeps_selection_visible() {
        assert_eq!(scroll_to(0.0, 0, 96.0), 0.0);
        assert_eq!(scroll_to(0.0, 5, 96.0), 6.0 * ROW - 96.0);
        assert_eq!(scroll_to(200.0, 1, 96.0), ROW);
        assert_eq!(scroll_to(64.0, 3, 96.0), 64.0);
    }
}
