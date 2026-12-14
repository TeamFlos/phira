use super::{chart::ChartSettings, BpmList, CtrlObject, JudgeLine, Matrix, Object, Point, Resource};
use crate::ext::SafeTexture;
pub use crate::{
    config::Mods,
    judge::{HitSound, JudgeStatus, LIMIT_BAD},
    parse::RPE_HEIGHT,
};
use macroquad::{prelude::*, window::TexturedQuad};
use std::ops::Deref;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod scheduler;
mod simd;
pub(crate) use simd::{PlainNoteCache, PlainNoteCuller};

const HOLD_PARTICLE_INTERVAL: f64 = 0.15;
const FADEOUT_TIME: f64 = 0.16;
const BAD_TIME: f64 = 0.5;

#[derive(Clone, Debug)]
pub enum NoteKind {
    Click,
    Hold { end_time: f64, end_height: f64 },
    Flick,
    Drag,
}

impl NoteKind {
    pub fn order(&self) -> i8 {
        match self {
            Self::Hold { .. } => 0,
            Self::Drag => 1,
            Self::Click => 2,
            Self::Flick => 3,
        }
    }
}

pub struct Note {
    pub object: Object,
    pub kind: NoteKind,
    pub hitsound: HitSound,
    pub time: f64,
    pub height: f64,
    pub speed: f64,
    pub color: Color,
    pub fx_color: Option<Color>,
    pub judge_area: f32,

    /// From the other side of the line
    pub above: bool,
    pub multiple_hint: bool,
    pub fake: bool,
    pub judge: JudgeStatus,
}

pub struct RenderConfig<'a> {
    pub settings: &'a ChartSettings,
    pub ctrl_obj: &'a mut CtrlObject,
    pub line_height: f64,
    pub appear_before: f64,
    pub draw_below: bool,
    pub incline_sin: f32,
}

/// Immutable CPU preparation values; GPU and audio state stays on the main thread.
pub(crate) struct RenderFrame {
    pub time: f64,
    pub aggressive: bool,
    pub double_hint: bool,
    pub mods: Mods,
    pub note_uniform_scale: bool,
    pub hold_keep_head: bool,
    pub hold_repeat: bool,
    pub hold_compact: bool,
    pub styles: [super::NoteStyle; 2],
    pub aspect_ratio: f32,
    pub alpha: f32,
    note_scales: [f32; 2],
    pub culler: Option<PlainNoteCuller>,
}

impl RenderFrame {
    pub fn new(res: &Resource) -> Self {
        let mut frame = Self {
            culler: None,
            time: res.time,
            aggressive: res.config.aggressive,
            double_hint: res.config.double_hint,
            mods: res.config.mods,
            note_uniform_scale: res.info.note_uniform_scale,
            hold_keep_head: res.res_pack.info.hold_keep_head,
            hold_repeat: res.res_pack.info.hold_repeat,
            hold_compact: res.res_pack.info.hold_compact,
            styles: [res.res_pack.note_style.clone(), res.res_pack.note_style_mh.clone()],
            aspect_ratio: res.aspect_ratio,
            alpha: res.alpha,
            note_scales: [
                res.note_width,
                res.res_pack.note_style_mh.click.width() / res.res_pack.note_style.click.width() * res.note_width,
            ],
        };
        frame.culler = PlainNoteCuller::new(&frame);
        frame
    }

    #[inline]
    fn note_scale(&self, highlighted: bool) -> f32 {
        self.note_scales[usize::from(highlighted)]
    }
}

pub(crate) struct NoteRenderContext<'a> {
    pub frame: &'a RenderFrame,
    pub model: Matrix,
    pub note_buffer: &'a mut super::resource::NoteBuffer,
}

impl Deref for NoteRenderContext<'_> {
    type Target = RenderFrame;

    fn deref(&self) -> &Self::Target {
        self.frame
    }
}

impl NoteRenderContext<'_> {
    #[inline]
    pub fn with_model(&mut self, model: Matrix, f: impl FnOnce(&mut Self)) {
        let previous = self.model;
        self.model = simd::compose_model(&previous, &model);
        f(self);
        self.model = previous;
    }
}

fn screen_quad_scalar(model: &Matrix, points: [Point; 4]) -> Option<[Point; 4]> {
    let p = points.map(|point| model.transform_point(&point));
    if p[0].x.min(p[1].x.min(p[2].x.min(p[3].x))) > 1.
        || p[0].x.max(p[1].x.max(p[2].x.max(p[3].x))) < -1.
        || p[0].y.min(p[1].y.min(p[2].y.min(p[3].y))) > 1.
        || p[0].y.max(p[1].y.max(p[2].y.max(p[3].y))) < -1.
    {
        None
    } else {
        Some(p)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn draw_tex(res: &mut NoteRenderContext, texture: &SafeTexture, order: i8, x: f32, y: f32, color: Color, size: Vec2, source: Rect) {
    let Vec2 { x: w, y: h } = size;
    if h < 0. {
        return;
    }
    let p = [Point::new(x, y), Point::new(x + w, y), Point::new(x + w, y + h), Point::new(x, y + h)];
    let model = &res.model;
    let Some(mut p) = simd::screen_quad(model, p) else {
        return;
    };
    let Rect { x: sx, y: sy, w: sw, h: sh } = source;

    p.swap(0, 3);
    p.swap(1, 2);

    let quad = TexturedQuad::new(p.map(|p| [p.x, p.y]), [sx, sy, sx + sw, sy + sh], color.into());
    res.note_buffer.push_quad((order, texture.batch_key()), texture.raw_miniquad_id(), quad);
}

#[inline]
fn draw_center(res: &mut NoteRenderContext, tex: &SafeTexture, order: i8, scale: f32, color: Color) {
    let hf = vec2(scale, tex.height() * scale / tex.width());
    draw_tex(res, tex, order, -hf.x, -hf.y, color, hf * 2., Rect::new(0., 0., 1., 1.));
}

impl Note {
    pub fn rotation(&self, line: &JudgeLine) -> f32 {
        line.object.rotation.now() + if self.above { 0. } else { 180. }
    }

    pub fn plain(&self) -> bool {
        !self.fake && !matches!(self.kind, NoteKind::Hold { .. }) && self.object.translation.1.keyframes.len() <= 1
    }

    pub(crate) fn update_effects(&mut self, res: &mut Resource, parent_rot: f32, parent_tr: &Matrix, ctrl_obj: &mut CtrlObject, line_height: f64) {
        if let Some(color) = if let JudgeStatus::Hold(perfect, at, ..) = &mut self.judge {
            if res.time > *at {
                *at += HOLD_PARTICLE_INTERVAL / res.config.speed as f64;
                Some(self.fx_color.unwrap_or_else(|| {
                    if *perfect {
                        res.res_pack.info.fx_perfect()
                    } else {
                        res.res_pack.info.fx_good()
                    }
                }))
            } else {
                None
            }
        } else {
            None
        } {
            self.init_ctrl_obj(ctrl_obj, line_height);
            res.with_model(parent_tr * self.now_transform(res, ctrl_obj, 0., 0.), |res| {
                res.emit_at_origin(parent_rot + if self.above { 0. } else { 180. }, color)
            });
        }
    }

    pub fn dead(&self) -> bool {
        (!matches!(self.kind, NoteKind::Hold { .. }) || matches!(self.judge, JudgeStatus::Judged)) && self.object.dead()
    }

    pub(super) fn init_ctrl_obj(&self, ctrl_obj: &mut CtrlObject, line_height: f64) {
        ctrl_obj.set_height((self.height - line_height + self.object.translation.1.now() as f64 / self.speed) * RPE_HEIGHT as f64 / 2.);
    }

    pub fn now_transform(&self, res: &Resource, ctrl_obj: &CtrlObject, base: f32, incline_sin: f32) -> Matrix {
        self.render_transform(res.aspect_ratio, res.info.note_uniform_scale, ctrl_obj, base, incline_sin)
    }

    #[inline]
    fn render_transform(&self, aspect_ratio: f32, note_uniform_scale: bool, ctrl_obj: &CtrlObject, base: f32, incline_sin: f32) -> Matrix {
        let mut tr = self.object.translation.now();
        let incline_val = 1. - incline_sin * (base * aspect_ratio + tr.y) * RPE_HEIGHT / 2. / 360.;
        tr.y /= aspect_ratio;
        tr.x *= if matches!(self.kind, NoteKind::Hold { .. }) {
            1.
        } else {
            incline_val * ctrl_obj.pos.now_opt().unwrap_or(1.)
        };
        tr.y += base;
        let mut scale = self.object.scale.now_with_def(1.0, 1.0);
        let ctrl_size = ctrl_obj.size.now_opt().unwrap_or(1.0);
        scale.x *= ctrl_size;
        if note_uniform_scale {
            scale.y *= ctrl_size;
        } else {
            scale.y = 1.0;
        };
        self.object.now_rotation().append_nonuniform_scaling(&scale).append_translation(&tr)
    }

    pub(crate) fn render_prepared(&self, res: &mut NoteRenderContext, config: &mut RenderConfig, bpm_list: &mut BpmList) -> bool {
        if matches!(self.judge, JudgeStatus::Judged) && !matches!(self.kind, NoteKind::Hold { .. }) {
            return false;
        }
        let bpm_queried = config.appear_before.is_finite();
        if bpm_queried {
            // TODO optimize
            let beat = bpm_list.beat(self.time);
            let time = bpm_list.time_beats(beat - config.appear_before);
            if time > res.time {
                return bpm_queried;
            }
        }
        let highlighted = res.double_hint && self.multiple_hint;
        let scale = res.note_scale(highlighted);
        let ctrl_obj = &mut config.ctrl_obj;
        self.init_ctrl_obj(ctrl_obj, config.line_height);
        if let NoteKind::Hold { end_time, .. } = self.kind {
            if res.time >= end_time {
                return bpm_queried;
            }
        }
        let mut color = Color {
            a: self.object.now_alpha(),
            ..self.color
        };
        color.a *= res.alpha * ctrl_obj.alpha.now_opt().unwrap_or(1.);
        let spd = self.speed * ctrl_obj.y.now_opt().unwrap_or(1.) as f64;

        let line_height = config.line_height / res.aspect_ratio as f64 * spd;
        let height = self.height / res.aspect_ratio as f64 * spd;

        let base = height - line_height;
        let cover_base = match self.kind {
            NoteKind::Hold { end_height, .. } if config.settings.hold_partial_cover => end_height / res.aspect_ratio as f64 * spd - line_height,
            _ => base,
        };

        if !config.draw_below
            && (((res.time - FADEOUT_TIME >= self.time || self.fake && res.time >= self.time) && !matches!(self.kind, NoteKind::Hold { .. }))
                || (self.time > res.time && cover_base <= -0.001))
        {
            return bpm_queried;
        }
        let order = self.kind.order();
        let style = &res.frame.styles[usize::from(highlighted)];
        let mod_alpha = if res.mods.contains(Mods::FADE_OUT) {
            ((self.time - res.time - LIMIT_BAD) / LIMIT_BAD).clamp(0., 1.)
        } else if res.mods.contains(Mods::FADE_IN) {
            (1. - (self.time - res.time - LIMIT_BAD) / LIMIT_BAD).clamp(0., 1.)
        } else {
            1.
        };
        let draw = |res: &mut NoteRenderContext, tex: &SafeTexture| {
            let mut color = color;
            if !config.draw_below {
                let alpha = (self.time - res.time).min(0.) / FADEOUT_TIME + 1.;
                color.a *= if self.fake && res.time >= self.time { 0. } else { alpha as f32 };
            }
            color.a *= mod_alpha as f32;
            res.with_model(self.render_transform(res.aspect_ratio, res.note_uniform_scale, ctrl_obj, base as f32, config.incline_sin), |res| {
                draw_center(res, tex, order, scale, color);
            });
        };
        match self.kind {
            NoteKind::Click => {
                draw(res, &style.click);
            }
            NoteKind::Hold { end_height, .. } => {
                res.with_model(self.render_transform(res.aspect_ratio, res.note_uniform_scale, ctrl_obj, 0., 0.), |res| {
                    if matches!(self.judge, JudgeStatus::Judged) {
                        // miss
                        color.a *= 0.5;
                    }
                    let end_height = end_height / res.aspect_ratio as f64 * spd;
                    color.a *= mod_alpha as f32;

                    let h = if self.time <= res.time { line_height } else { height };
                    let bottom = (h - line_height) as f32;
                    let top = (end_height - line_height) as f32;
                    let tex = &style.hold;
                    let ratio = style.hold_ratio();
                    // body
                    // TODO (end_height - height) is not always total height
                    let (body, source) = if res.hold_repeat {
                        let body = style.hold_body.as_ref().unwrap();
                        (body, Rect::new(0., 0., 1., (top - bottom) / scale / 2. * body.width() / body.height()))
                    } else {
                        (tex, style.hold_body_rect())
                    };
                    draw_tex(res, body, order, -scale, bottom, color, vec2(scale * 2., top - bottom), source);
                    // head
                    if res.time < self.time || res.hold_keep_head {
                        let r = style.hold_head_rect();
                        let hf = vec2(scale, r.h / r.w * scale * ratio);
                        draw_tex(res, tex, order, -scale, bottom - if res.hold_compact { hf.y } else { hf.y * 2. }, color, hf * 2., r);
                    }
                    // tail
                    let r = style.hold_tail_rect();
                    let hf = vec2(scale, r.h / r.w * scale * ratio);
                    draw_tex(res, tex, order, -scale, top - if res.hold_compact { hf.y } else { 0. }, color, hf * 2., r);
                });
            }
            NoteKind::Flick => {
                draw(res, &style.flick);
            }
            NoteKind::Drag => {
                draw(res, &style.drag);
            }
        }
        bpm_queried
    }
}

pub struct BadNote {
    pub time: f64,
    pub kind: NoteKind,
    pub matrix: Matrix,
}

impl BadNote {
    pub fn render(&self, res: &mut Resource) -> bool {
        if res.time > self.time + BAD_TIME {
            return false;
        }
        let frame = RenderFrame::new(res);
        let mut context = NoteRenderContext {
            frame: &frame,
            model: *res.model_stack.last().unwrap(),
            note_buffer: &mut res.note_buffer.borrow_mut(),
        };
        context.with_model(self.matrix, |res| {
            let style = &res.frame.styles[0];
            draw_center(
                res,
                match &self.kind {
                    NoteKind::Click => &style.click,
                    NoteKind::Drag => &style.drag,
                    NoteKind::Flick => &style.flick,
                    _ => unreachable!(),
                },
                self.kind.order(),
                res.note_scale(false),
                Color::new(0.423529, 0.262745, 0.262745, ((self.time - res.time).max(-1.) / BAD_TIME + 1.) as f32),
            );
        });
        true
    }
}
