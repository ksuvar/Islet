//! Camera mirror tab, and [`Mirror`], the reusable preview (the Calls tab embeds one too).
//! The camera opens only while the mirror is visible and is released the moment it hides; frames redraw the
//! card at the camera's own rate (`camera.frame` wake-ups), never faster. The preview is flipped
//! horizontally, aspect-filled and rounded; "ring light" puts a bright frame around it. With several
//! cameras a button switches between them (saved in `calls.camera`).

use super::{Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::a11y::{Access, Role};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::services::capture::camera::Camera;
use crate::settings::{Settings, touched};
use serde_json::Value;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Matrix3x2;

const W: f32 = 440.0;
const H: f32 = 264.0;

/// A live, mirrored camera preview. Call `set_visible`, forward `on_event`, `draw` it.
#[derive(Default)]
pub struct Mirror {
    cam: Option<Camera>,
    /// (gpu generation, w, h, bitmap) of the uploaded frame.
    bmp: Option<(u32, u32, u32, ID2D1Bitmap1)>,
    seq: u64,
    /// [(name, symbolic link)] as the camera thread found them.
    pub devices: Vec<(String, String)>,
    error: Option<String>,
}

impl Mirror {
    pub fn set_visible(&mut self, ctx: &mut Ctx, on: bool) {
        if on && self.cam.is_none() {
            self.error = None;
            self.cam = Some(Camera::open(ctx.settings().calls.camera.clone(), ctx.sender.clone()));
        } else if !on && self.cam.is_some() {
            self.cam = None;
            self.bmp = None;
            self.seq = 0;
            crate::app::schedule_trim(ctx, 2000);
        }
    }

    pub fn is_open(&self) -> bool {
        self.cam.is_some()
    }

    /// Returns true when the mirror needs a redraw.
    pub fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) -> bool {
        match ev {
            Event::Custom("camera.frame", _) => self.cam.is_some(),
            Event::Custom("camera.devices", Value::Array(list)) => {
                self.devices = list.iter().filter_map(|v| Some((v[0].as_str()?.to_string(), v[1].as_str()?.to_string()))).collect();
                self.cam.is_some()
            }
            Event::Custom("camera.error", Value::String(e)) if self.cam.is_some() => {
                self.error = Some(e.clone());
                true
            }
            Event::SettingsChanged(p) if touched(p, "calls.camera") && self.cam.is_some() => {
                // Reopen on the chosen device.
                self.set_visible(ctx, false);
                self.set_visible(ctx, true);
                true
            }
            _ => false,
        }
    }

    /// Switches `calls.camera` to the next device (wraps around).
    pub fn next_camera(&self, ctx: &mut Ctx) {
        let cur = &ctx.settings().calls.camera;
        let i = self.devices.iter().position(|d| &d.1 == cur).map_or(1, |i| i + 1) % self.devices.len().max(1);
        if let Some((_, link)) = self.devices.get(i) {
            let link = link.clone();
            ctx.update_settings("calls.camera", |s| s.calls.camera = link);
        }
    }

    fn upload(&mut self, c: &Canvas) {
        let Some(cam) = &self.cam else { return };
        let generation = c.gpu.generation;
        let (seq, bmp) = (&mut self.seq, &mut self.bmp);
        cam.with_frame(|f| {
            if f.seq == 0 || (f.seq == *seq && bmp.as_ref().is_some_and(|b| b.0 == generation)) {
                return;
            }
            *seq = f.seq;
            let fits = bmp.as_ref().is_some_and(|b| b.0 == generation && b.1 == f.w && b.2 == f.h);
            if fits {
                if let Some((_, _, _, b)) = bmp.as_ref() {
                    unsafe {
                        let _ = b.CopyFromMemory(None, f.bgra.as_ptr() as _, f.w * 4);
                    }
                }
            } else {
                *bmp = c.bitmap_from_bgra(f.w, f.h, &f.bgra).map(|b| (generation, f.w, f.h, b));
            }
        });
    }

    /// Draws the preview into `r` (rounded by `radius`).
    pub fn draw(&mut self, c: &mut Canvas, r: Rect, radius: f32, a: f32) {
        self.upload(c);
        let p = c.pal;
        match &self.bmp {
            Some((_, _, _, b)) => draw_mirrored(c, b, r, radius, a),
            None => {
                c.fill_rrect(r, radius, if p.oled { Color::BLACK } else { p.control }.alpha(a));
                c.stroke_rrect(r.inset(0.5, 0.5), radius, p.hairline.alpha(a), 1.0);
                let (glyph, msg) = match &self.error {
                    Some(_) if self.devices.is_empty() => ('\u{E8B8}', t("camera.none")),
                    Some(_) => ('\u{E783}', t("camera.error")),
                    None => ('\u{E8B8}', t("camera.starting")),
                };
                c.icon(glyph, Rect::new(r.x, r.cy() - 34.0, r.w, 32.0), 22.0, p.fg3.alpha(a));
                c.text(msg, Rect::new(r.x + 12.0, r.cy() + 2.0, r.w - 24.0, 22.0), Font::ui(13.0).center(), p.fg2.alpha(a));
            }
        }
    }
}

/// `bmp` aspect-filled into `r`, flipped horizontally (a mirror), rounded corners.
fn draw_mirrored(c: &Canvas, bmp: &ID2D1Bitmap1, r: Rect, radius: f32, opacity: f32) {
    unsafe {
        let s = bmp.GetPixelSize();
        let (bw, bh) = (s.width.max(1) as f32, s.height.max(1) as f32);
        let k = (r.w / bw).max(r.h / bh);
        let (dw, dh) = (bw * k, bh * k);
        let (ox, oy) = (r.x + (r.w - dw) / 2.0, r.y + (r.h - dh) / 2.0);
        let props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
        };
        let Ok(brush) = c.dc.CreateBitmapBrush(bmp, Some(&props), None) else { return };
        brush.SetTransform(&Matrix3x2 { m11: -k, m12: 0.0, m21: 0.0, m22: k, m31: ox + dw, m32: oy });
        brush.SetOpacity(opacity);
        c.fill_rrect_with(r, radius, &brush.into());
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Switch,
    Ring,
}

#[derive(Default)]
pub struct CameraTab {
    mirror: Mirror,
    ring: bool,
    hover: Option<Hit>,
    r: Rect,
}

impl CameraTab {
    fn video(&self) -> Rect {
        Rect::new(self.r.x + 16.0, self.r.y + 2.0, W - 32.0, H - 10.0)
    }

    fn buttons(&self) -> Vec<(Hit, Rect)> {
        let v = self.video();
        let (s, y) = (34.0, v.b() - 34.0 - 10.0);
        let mut b = vec![(Hit::Ring, Rect::new(v.r() - 10.0 - s, y, s, s))];
        if self.mirror.devices.len() > 1 {
            b.push((Hit::Switch, Rect::new(v.r() - 10.0 - 2.0 * s - 8.0, y, s, s)));
        }
        b
    }
}

impl Tab for CameraTab {
    fn id(&self) -> &'static str {
        "camera"
    }
    fn icon(&self) -> char {
        '\u{E8B8}'
    }
    fn title(&self) -> &'static str {
        "tab.camera"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.calls.mirror
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && touched(p, "calls.mirror_ring_light")
        {
            self.ring = ctx.settings().calls.mirror_ring_light;
            if self.mirror.is_open() {
                ctx.request_frame();
            }
        }
        if self.mirror.on_event(ctx, ev) {
            ctx.request_frame();
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.ring = ctx.settings().calls.mirror_ring_light;
        self.mirror.set_visible(ctx, visible);
        if !visible {
            self.hover = None;
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let v = self.video();
        if self.ring {
            // A bright frame lights the face like a ring light.
            c.fill_rrect(v, 18.0, Color::WHITE.alpha(a));
            self.mirror.draw(c, v.inset(10.0, 10.0), 10.0, a);
        } else {
            self.mirror.draw(c, v, 14.0, a);
        }
        for (hit, br) in self.buttons() {
            let hot = self.hover == Some(hit);
            c.fill_circle(br.cx(), br.cy(), br.w / 2.0, Color::BLACK.alpha(a * if hot { 0.65 } else { 0.45 }));
            let (glyph, on) = match hit {
                Hit::Ring => ('\u{E706}', self.ring),
                Hit::Switch => ('\u{E8AB}', false),
            };
            c.icon(glyph, br, 15.0, if on { Color::rgb(0xFFD60A) } else { Color::WHITE }.alpha(a));
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let hit = if p.kind == PointerKind::Leave { None } else { self.buttons().into_iter().find(|b| b.1.contains(p.x, p.y)).map(|b| b.0) };
        let redraw = hit != self.hover;
        self.hover = hit;
        if p.kind == PointerKind::Up {
            match hit {
                Some(Hit::Ring) => {
                    let on = !self.ring;
                    ctx.update_settings("calls.mirror_ring_light", |s| s.calls.mirror_ring_light = on);
                }
                Some(Hit::Switch) => self.mirror.next_camera(ctx),
                None => {}
            }
        }
        redraw
    }

    fn access(&self) -> Option<Access> {
        let name = match self.hover? {
            Hit::Ring => t("camera.ring_light"),
            Hit::Switch => t("camera.switch"),
        };
        Some(Access { name: name.to_string(), role: Role::Button, value: None })
    }
}
