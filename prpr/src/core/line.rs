#[cfg(not(target_arch = "wasm32"))]
use super::note::scheduler::{History, NoteWorkers, TailQueue};
use super::{chart::ChartSettings, object::CtrlObject, Anim, AnimFloat, BpmList, Matrix, Note, Object, Point, RenderConfig, Resource, Vector};
use super::{
    note::{NoteRenderContext, PlainNoteCuller, RenderFrame},
    resource::NoteBuffer,
};
use crate::{
    ext::{get_viewport, NotNanExt, SafeTexture},
    judge::JudgeStatus,
    ui::Ui,
};
use macroquad::prelude::*;
use macroquad::texture::{render_target, RenderTarget};
use nalgebra::Rotation2;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use serde::Deserialize;
use std::{cell::RefCell, ops::Range};
#[cfg(not(target_arch = "wasm32"))]
use std::{sync::Arc, time::Instant};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum UIElement {
    Pause = 1,
    ComboNumber = 2,
    Combo = 3,
    Score = 4,
    Bar = 5,
    Name = 6,
    Level = 7,
}

impl UIElement {
    pub fn from_u8(val: u8) -> Option<Self> {
        Some(match val {
            1 => Self::Pause,
            2 => Self::ComboNumber,
            3 => Self::Combo,
            4 => Self::Score,
            5 => Self::Bar,
            6 => Self::Name,
            7 => Self::Level,
            _ => return None,
        })
    }
}

pub struct GifFrames {
    /// time of each frame in milliseconds
    frames: Vec<(u128, SafeTexture)>,
    /// milliseconds
    total_time: u128,
}

impl GifFrames {
    pub fn new(frames: Vec<(u128, SafeTexture)>) -> Self {
        let total_time = frames.iter().map(|(time, _)| *time).sum();
        Self { frames, total_time }
    }

    pub fn get_time_frame(&self, time: u128) -> &SafeTexture {
        let mut time = time % self.total_time;
        for (t, frame) in &self.frames {
            if time < *t {
                return frame;
            }
            time -= t;
        }
        &self.frames.last().unwrap().1
    }

    pub fn get_prog_frame(&self, prog: f32) -> &SafeTexture {
        let time = (prog * self.total_time as f32) as u128;
        self.get_time_frame(time)
    }

    pub fn total_time(&self) -> u128 {
        self.total_time
    }
}

#[derive(Default)]
pub enum JudgeLineKind {
    #[default]
    Normal,
    Texture(SafeTexture, String),
    TextureGif(Anim<f32>, GifFrames, String),
    Text(Anim<String>),
    Paint(Anim<f32>, RefCell<(Option<RenderTarget>, bool)>),
}

#[derive(Clone, Default)]
pub struct JudgeLineCache {
    plain_cull: super::note::PlainNoteCache,
    update_order: Vec<u32>,
    not_plain_count: usize,
    not_plain_above_count: usize,
    not_plain_grouped: bool,
    above_indices: Vec<Range<usize>>,
    below_indices: Vec<Range<usize>>,
}

impl JudgeLineCache {
    pub fn new(notes: &mut [Note]) -> Self {
        notes
            .sort_by_key(|it| (it.plain(), !it.above, it.speed.not_nan(), ((it.height + it.object.translation.1.now() as f64) * it.speed).not_nan()));
        let mut res = Self::default();
        res.reset(notes);
        res
    }

    pub(crate) fn reset(&mut self, notes: &[Note]) {
        self.plain_cull = super::note::PlainNoteCache::new(notes);
        self.update_order.clear();
        self.update_order.extend(0..notes.len() as u32);
        self.above_indices.clear();
        self.below_indices.clear();
        let mut index = notes.iter().position(|it| it.plain()).unwrap_or(notes.len());
        self.not_plain_count = index;
        self.not_plain_above_count = notes[..index].iter().take_while(|it| it.above).count();
        self.not_plain_grouped = !notes[self.not_plain_above_count..index].iter().any(|it| it.above);
        // Preserve the first above/below split even for an edited, unsorted tail.
        for (above, ranges) in [(true, &mut self.above_indices), (false, &mut self.below_indices)] {
            while index < notes.len() && (!above || notes[index].above) {
                let start = index;
                let speed = notes[start].speed;
                index += 1;
                while index < notes.len() && (!above || notes[index].above) && notes[index].speed == speed {
                    index += 1;
                }
                ranges.push(start..index);
            }
        }
    }

    fn side(&self, above: bool) -> (Range<usize>, &[Range<usize>]) {
        let complex = if !self.not_plain_grouped {
            0..self.not_plain_count
        } else if above {
            0..self.not_plain_above_count
        } else {
            self.not_plain_above_count..self.not_plain_count
        };
        (complex, if above { &self.above_indices } else { &self.below_indices })
    }
}

pub struct JudgeLine {
    pub object: Object,
    pub ctrl_obj: RefCell<CtrlObject>,
    pub kind: JudgeLineKind,
    /// Height Animation, decribes the `height` of the line at a specific time
    ///
    /// The `height` here can be considered as the absolute 'y' coordinate of the notes attached to this line, which is calculated by
    /// ∫ v(t) dt, where v(t) is the speed of the line at time t.
    pub height: AnimFloat,
    pub incline: AnimFloat,
    pub notes: Vec<Note>,
    pub color: Anim<Color>,
    pub parent: Option<usize>,
    pub rot_with_parent: bool,
    pub z_index: i32,
    /// Whether to show notes below the line, here below is defined in the time axis, which means the note should already be judged
    ///
    /// TODO: Not sure
    pub show_below: bool,
    pub attach_ui: Option<UIElement>,

    pub cache: JudgeLineCache,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LineLocalTransform {
    pub time: f64,
    pub rotation: f32,
    pub translation: Vector,
}

#[derive(Clone, Copy)]
pub(crate) struct LineRenderTask<'a> {
    object: &'a Object,
    height: &'a AnimFloat,
    incline: &'a AnimFloat,
    color: &'a Anim<Color>,
    animation: LineRenderAnimation<'a>,
    notes: &'a [Note],
    cache: &'a JudgeLineCache,
    show_below: bool,
}

#[derive(Clone, Copy)]
enum LineRenderAnimation<'a> {
    None,
    Float(&'a AnimFloat),
    Text(&'a Anim<String>),
}

#[derive(Default)]
struct LineVisual {
    alpha: f32,
    color: Option<Color>,
    model: Matrix,
    scaled_model: Matrix,
    scaled: bool,
    progress: f32,
    text: String,
}

impl LineVisual {
    fn set_scale(&mut self, object: &Object) {
        // Thickness historically uses zero for a missing Y scale, geometry uses one.
        let scale_y = object.scale.1.now_opt();
        let scale = Vector::new(object.scale.0.now_opt().unwrap_or(1.), scale_y.unwrap_or(1.));
        self.scaled = (scale_y.unwrap_or_default() - 1.).abs() > 1e-4;
        self.scaled_model = self.model * Matrix::new_nonuniform_scaling(&scale);
    }
}

#[derive(Default)]
pub(crate) struct LineRenderBuffer {
    visual: LineVisual,
    notes: NoteBuffer,
    ctrl: CtrlObject,
    bpm: BpmList,
    bpm_queried: bool,
    #[cfg(not(target_arch = "wasm32"))]
    chunks: Vec<NoteRenderChunk>,
    #[cfg(not(target_arch = "wasm32"))]
    history: History,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct NoteRenderChunk {
    range: Range<usize>,
    above: bool,
    plain: bool,
    notes: NoteBuffer,
}

impl LineRenderTask<'_> {
    pub(crate) fn prepare(
        self,
        buffer: &mut LineRenderBuffer,
        frame: &RenderFrame,
        bpm: &BpmList,
        settings: &ChartSettings,
        #[cfg(not(target_arch = "wasm32"))] workers: Option<&NoteWorkers>,
    ) {
        // Snapshot animation even for decorative lines without notes.
        buffer.visual.alpha = self.object.alpha.now_opt().unwrap_or(1.0) * frame.alpha;
        buffer.visual.color = self.color.now_opt();
        buffer.visual.set_scale(self.object);
        match self.animation {
            LineRenderAnimation::Float(anim) => buffer.visual.progress = anim.now(),
            LineRenderAnimation::Text(anim) => buffer.visual.text = anim.now(),
            LineRenderAnimation::None => {}
        }
        buffer.notes.clear();
        buffer.bpm_queried = false;
        if self.notes.is_empty() {
            return;
        }
        let mut appear_before = f64::INFINITY;
        let mut draw_below = self.show_below;
        let alpha = buffer.visual.alpha;
        if alpha < 0. {
            if !settings.pe_alpha_extension {
                return;
            }
            match (-alpha).floor() as u32 {
                1 => return,
                2 => draw_below = false,
                w if (100..1000).contains(&w) => appear_before = (w as f64 - 100.) / 10.,
                _ => {}
            }
        }
        let mut context = NoteRenderContext {
            frame,
            model: buffer.visual.model,
            note_buffer: &mut buffer.notes,
        };
        let mut config = RenderConfig {
            settings,
            ctrl_obj: &mut buffer.ctrl,
            line_height: self.height.now() as f64,
            appear_before,
            draw_below,
            incline_sin: self.incline.now_opt().map(|it| it.to_radians().sin()).unwrap_or_default(),
            ctrl_identity: false,
        };
        config.ctrl_identity = config.ctrl_obj.is_identity();
        let agg = frame.aggressive;
        let ctrl = &config.ctrl_obj;
        let simple = !appear_before.is_finite() && ctrl.alpha.is_default() && ctrl.size.is_default() && ctrl.pos.is_default() && ctrl.y.is_default();
        let culler = if simple && config.incline_sin == 0. && self.notes.len() >= 8 {
            frame.culler.as_ref()
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(workers) = workers.filter(|_| simple && (self.notes.len() >= 2048 || self.cache.not_plain_count >= 256)) {
            self.prepare_chunks(&mut context, &mut config, &mut buffer.chunks, &mut buffer.history, culler, workers);
            return;
        }
        if config.appear_before.is_finite() {
            buffer.bpm.clone_from(bpm);
        }
        // These bounds are consumed only by aggressive early termination.
        let (height_above, height_below) = if agg {
            let inverse = context.model.try_inverse().unwrap();
            let screen_to_world = |point| inverse.transform_point(&point);
            let (vw, vh) = (1.1, 1.);
            let p = [
                screen_to_world(Point::new(-vw, -vh)),
                screen_to_world(Point::new(-vw, vh)),
                screen_to_world(Point::new(vw, -vh)),
                screen_to_world(Point::new(vw, vh)),
            ];
            (p[0].y.max(p[1].y.max(p[2].y.max(p[3].y))) * frame.aspect_ratio, -p[0].y.min(p[1].y.min(p[2].y.min(p[3].y))) * frame.aspect_ratio)
        } else {
            (0., 0.)
        };
        let mut render_side = |above: bool, context: &mut NoteRenderContext| {
            let (complex, indices) = self.cache.side(above);
            for note in &self.notes[complex] {
                if self.cache.not_plain_grouped || note.above == above {
                    buffer.bpm_queried |= note.render_prepared(context, &mut config, &mut buffer.bpm);
                }
            }
            let height = if above { height_above } else { height_below };
            for range in indices {
                let index = range.start;
                let speed = self.notes[index].speed;
                if speed.is_nan() {
                    continue;
                }
                if let Some(culler) = culler {
                    let limit = height as f64 / speed;
                    if culler.render_group(
                        &self.notes[range.clone()],
                        &self.cache.plain_cull,
                        index,
                        agg.then_some(limit),
                        context,
                        &mut config,
                        &mut buffer.bpm,
                    ) {
                        continue;
                    }
                }
                let limit = height as f64 / speed;
                for note in self.notes[range.clone()].iter() {
                    if agg && note.height - config.line_height + note.object.translation.1.now() as f64 > limit {
                        break;
                    }
                    buffer.bpm_queried |= note.render_prepared(context, &mut config, &mut buffer.bpm);
                }
            }
        };
        render_side(true, &mut context);
        context.with_model(Matrix::identity().append_nonuniform_scaling(&Vector::new(1.0, -1.0)), |context| render_side(false, context));
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_chunks(
        &self,
        context: &mut NoteRenderContext,
        config: &mut RenderConfig,
        storage: &mut Vec<NoteRenderChunk>,
        history: &mut History,
        culler: Option<&PlainNoteCuller>,
        workers: &NoteWorkers,
    ) {
        let frame = context.frame;
        let model = context.model;
        let agg = frame.aggressive;
        // These bounds are consumed only by aggressive early termination.
        let (height_above, height_below) = if agg {
            let inverse = context.model.try_inverse().unwrap();
            let screen_to_world = |point| inverse.transform_point(&point);
            let (vw, vh) = (1.1, 1.);
            let p = [
                screen_to_world(Point::new(-vw, -vh)),
                screen_to_world(Point::new(-vw, vh)),
                screen_to_world(Point::new(vw, -vh)),
                screen_to_world(Point::new(vw, vh)),
            ];
            (p[0].y.max(p[1].y.max(p[2].y.max(p[3].y))) * frame.aspect_ratio, -p[0].y.min(p[1].y.min(p[2].y.min(p[3].y))) * frame.aspect_ratio)
        } else {
            (0., 0.)
        };
        let mut count = 0;
        let mut add = |range: Range<usize>, above, plain| {
            // Both chunk sizes preserve four-note SIMD boundaries. Buffers
            // survive frames; workers never append into another worker output.
            let size = if plain { 512 } else { 128 };
            for start in (range.start..range.end).step_by(size) {
                if count == storage.len() {
                    storage.push(NoteRenderChunk::default());
                }
                let chunk = &mut storage[count];
                chunk.range = start..(start + size).min(range.end);
                chunk.above = above;
                chunk.plain = plain;
                count += 1;
            }
        };
        for above in [true, false] {
            let (complex, indices) = self.cache.side(above);
            add(complex, above, false);
            for range in indices {
                add(range.clone(), above, true);
            }
        }
        let chunks = &mut storage[..count];
        let render_chunk = |chunk: &mut NoteRenderChunk| {
            chunk.notes.clear();
            let mut ctrl = CtrlObject::default();
            let mut bpm = BpmList::default();
            let mut config = RenderConfig {
                ctrl_obj: &mut ctrl,
                ctrl_identity: true,
                ..*config
            };
            let mut context = NoteRenderContext {
                frame,
                model,
                note_buffer: &mut chunk.notes,
            };
            let mut render = |context: &mut NoteRenderContext| {
                let notes = &self.notes[chunk.range.clone()];
                if chunk.plain && notes[0].speed.is_nan() {
                    return;
                }
                let limit = (agg && chunk.plain).then(|| {
                    let height = if chunk.above { height_above } else { height_below };
                    height as f64 / notes[0].speed
                });
                if chunk.plain
                    && culler.is_some_and(|culler| {
                        culler.render_group(notes, &self.cache.plain_cull, chunk.range.start, limit, context, &mut config, &mut bpm)
                    })
                {
                    return;
                }
                if agg && chunk.plain {
                    let limit = limit.unwrap();
                    for note in notes {
                        if note.height - config.line_height + note.object.translation.1.now() as f64 > limit {
                            break;
                        }
                        note.render_prepared(context, &mut config, &mut bpm);
                    }
                    return;
                }
                for note in notes {
                    if !chunk.plain && note.above != chunk.above {
                        continue;
                    }
                    note.render_prepared(context, &mut config, &mut bpm);
                }
            };
            if chunk.above {
                render(&mut context);
            } else {
                context.with_model(Matrix::identity().append_nonuniform_scaling(&Vector::new(1., -1.)), render);
            }
        };
        if count < 8 || !workers.available() {
            chunks.par_iter_mut().with_max_len(1).for_each(render_chunk);
        } else if history.allows(chunks.iter().map(|chunk| usize::from(chunk.plain))) {
            let items = chunks.iter_mut().map(|chunk| (usize::from(chunk.plain), std::mem::take(chunk)));
            let queue = Arc::new(TailQueue::new(frame.time.to_bits(), items, *history));
            workers.assist(
                count,
                || {
                    let Some(mut work) = queue.request_tail() else { return false };
                    let started = Instant::now();
                    render_chunk(&mut work.data);
                    queue.helper_done(&work, started.elapsed());
                    let sent = Instant::now();
                    let queue = Arc::clone(&queue);
                    workers.submit(move || queue.delivered(work, sent));
                    true
                },
                || {
                    while let Some(mut work) = queue.front() {
                        let started = Instant::now();
                        render_chunk(&mut work.data);
                        queue.primary_done(work, started.elapsed());
                    }
                },
            );
            *history = queue.finish(chunks);
        } else {
            // Sample one chunk of each fixed size while doing useful work.
            // A rejected prediction keeps the existing Rayon path and does
            // not allocate queues or wake the recording pool.
            history.next_sample();
            let mut samples = [None; 2];
            for (index, chunk) in chunks.iter_mut().enumerate() {
                let class = usize::from(chunk.plain);
                if samples[class].is_none() && history.needs_sample(class) {
                    let started = Instant::now();
                    render_chunk(chunk);
                    history.observe_primary(class, started.elapsed());
                    samples[class] = Some(index);
                }
            }
            chunks.par_iter_mut().enumerate().with_max_len(1).for_each(|(index, chunk)| {
                if samples[usize::from(chunk.plain)] != Some(index) {
                    render_chunk(chunk);
                }
            });
        }
        for chunk in chunks.iter() {
            context.note_buffer.append(&chunk.notes);
        }
        // Default controls have no animation cursor to advance. Only the last
        // eligible note in draw order determines their final height.
        if let Some(note) = chunks.iter().rev().find_map(|chunk| {
            let notes = &self.notes[chunk.range.clone()];
            if chunk.plain && notes[0].speed.is_nan() {
                return None;
            }
            notes.iter().rev().find(|note| {
                (chunk.plain || note.above == chunk.above)
                    && (!matches!(note.judge, JudgeStatus::Judged) || matches!(note.kind, super::NoteKind::Hold { .. }))
            })
        }) {
            note.init_ctrl_obj(config.ctrl_obj, config.line_height);
        }
    }
}

impl JudgeLine {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn pending_updates(&self) -> usize {
        self.cache.update_order.len()
    }

    // Workers own disjoint mutable lines. GPU state and effects stay on the main thread.
    pub(crate) fn prepare_update(&mut self, time: f64, parallel: bool) -> LineLocalTransform {
        self.object.set_time(time);
        self.height.set_time(time);
        self.incline.set_time(time);
        self.color.set_time(time);
        match &mut self.kind {
            JudgeLineKind::Text(anim) => anim.set_time(time),
            JudgeLineKind::Paint(anim, ..) | JudgeLineKind::TextureGif(anim, ..) => anim.set_time(time),
            _ => {}
        }
        fn update_notes(notes: &mut [Note], ids: &[u32], offset: usize, time: f64, parallel: bool) {
            // Sorted active IDs split the notes into disjoint mutable spans.
            #[cfg(not(target_arch = "wasm32"))]
            if parallel && ids.len() > 128 {
                let (left, right) = ids.split_at(ids.len().div_ceil(128) / 2 * 128);
                let middle = right[0] as usize;
                let (before, after) = notes.split_at_mut(middle - offset);
                rayon::join(|| update_notes(before, left, offset, time, true), || update_notes(after, right, middle, time, true));
                return;
            }
            for &id in ids {
                notes[id as usize - offset].object.set_time(time);
            }
        }
        let active = &self.cache.update_order;
        update_notes(&mut self.notes, active, 0, time, parallel && active.len() >= 1024);
        LineLocalTransform {
            time,
            rotation: self.object.rotation.now(),
            translation: self.object.translation.now(),
        }
    }

    // Keep the original line/note traversal here, including Hold deadlines,
    // control-curve cursors, particle RNG and effects for newly dead notes.
    pub(crate) fn finish_update(&mut self, res: &mut Resource, tr: Matrix, parent_rot: f32) {
        let line_height = self.height.now();
        let ctrl_obj = self.ctrl_obj.get_mut();
        self.cache.update_order.retain(|id| {
            let note = &mut self.notes[*id as usize];
            note.update_effects(res, parent_rot, &tr, ctrl_obj, line_height as f64);
            !note.dead()
        });
        for ranges in [&mut self.cache.above_indices, &mut self.cache.below_indices] {
            ranges.retain_mut(|range| {
                while range.start < range.end && matches!(self.notes[range.start].judge, JudgeStatus::Judged) {
                    range.start += 1;
                }
                range.start < range.end
            });
        }
    }

    pub fn fetch_rot(&self, lines: &[JudgeLine]) -> f32 {
        let mut rot = self.object.rotation.now();
        if self.rot_with_parent {
            if let Some(parent) = self.parent {
                rot += lines[parent].fetch_rot(lines);
            }
        }
        rot
    }

    pub fn fetch_pos(&self, res: &Resource, lines: &[JudgeLine]) -> Vector {
        if let Some(parent) = self.parent {
            let parent = &lines[parent];
            let parent_translation = parent.fetch_pos(res, lines);
            return parent_translation + Rotation2::new(parent.fetch_rot(lines).to_radians()) * self.object.now_translation(res);
        }
        self.object.now_translation(res)
    }

    pub fn now_transform(&self, res: &Resource, lines: &[JudgeLine]) -> Matrix {
        Rotation2::new(self.fetch_rot(lines).to_radians())
            .to_homogeneous()
            .append_translation(&self.fetch_pos(res, lines))
    }

    pub(crate) fn render_task<'a>(&'a self, res: &Resource, line_matrix: Matrix, buffer: &mut LineRenderBuffer) -> LineRenderTask<'a> {
        // Keep control state in the persistent buffer instead of moving its
        // four animations through the per-frame task vector.
        std::mem::swap(&mut *self.ctrl_obj.borrow_mut(), &mut buffer.ctrl);
        buffer.visual.model = res.model_stack.last().unwrap() * line_matrix;
        LineRenderTask {
            object: &self.object,
            height: &self.height,
            incline: &self.incline,
            color: &self.color,
            animation: match &self.kind {
                JudgeLineKind::Text(anim) => LineRenderAnimation::Text(anim),
                JudgeLineKind::Paint(anim, ..) | JudgeLineKind::TextureGif(anim, ..) => LineRenderAnimation::Float(anim),
                _ => LineRenderAnimation::None,
            },
            notes: &self.notes,
            cache: &self.cache,
            show_below: self.show_below,
        }
    }

    pub(crate) fn render_prepared(
        &self,
        ui: &mut Ui,
        res: &mut Resource,
        bpm_list: &mut BpmList,
        id: usize,
        cull_zero_alpha: bool,
        buffer: &mut LineRenderBuffer,
    ) {
        let visual = &buffer.visual;
        if res.config.chart_debug {
            res.apply_model_of(&visual.model, |_| {
                ui.text(id.to_string()).pos(0., -0.01).anchor(0.5, 1.).size(0.8).draw();
            });
        }
        let alpha = visual.alpha.max(0.);
        let mut color = visual.color.unwrap_or(WHITE);
        color.a = alpha;
        let draw_image = |texture: &SafeTexture| {
            let size = vec2(texture.width(), texture.height());
            draw_texture_ex(
                texture,
                -size.x / 2.,
                -size.y / 2.,
                color,
                DrawTextureParams {
                    dest_size: Some(size),
                    flip_y: true,
                    ..Default::default()
                },
            );
        };
        res.apply_model_of(&visual.scaled_model, |res| match &self.kind {
            JudgeLineKind::Normal => {
                let mut color = visual.color.unwrap_or(res.judge_line_color);
                color.a *= alpha;
                let len = res.info.line_length;
                let thickness = if visual.scaled { 0.0076 } else { 0.01 };
                if cull_zero_alpha {
                    draw_line_zero_alpha_culled(-len, 0., len, 0., thickness, color);
                } else {
                    draw_line(-len, 0., len, 0., thickness, color);
                }
            }
            JudgeLineKind::Texture(texture, _) => {
                if alpha != 0. {
                    draw_image(texture);
                }
            }
            JudgeLineKind::TextureGif(_, frames, _) => draw_image(frames.get_prog_frame(visual.progress)),
            JudgeLineKind::Text(_) => {
                res.apply_model_of(&Matrix::identity().append_nonuniform_scaling(&Vector::new(1., -1.)), |_| {
                    ui.text(&visual.text)
                        .pos(0., 0.)
                        .anchor(0.5, 0.5)
                        .size(1.)
                        .color(color)
                        .multiline()
                        .draw();
                });
            }
            JudgeLineKind::Paint(_, state) => {
                let mut color = color;
                color.a *= 2.55;
                let mut gl = unsafe { get_internal_gl() };
                let mut guard = state.borrow_mut();
                let vp = get_viewport();
                let pass = guard
                    .0
                    .get_or_insert_with(|| render_target(vp.2 as _, vp.3 as _))
                    .render_pass
                    .raw_miniquad_id();
                gl.flush();
                let old_pass = gl.quad_gl.get_active_render_pass();
                gl.quad_gl.render_pass(Some(pass));
                gl.quad_gl.viewport(None);
                let size = visual.progress;
                if size <= 0. {
                    if guard.1 {
                        clear_background(Color::default());
                        guard.1 = false;
                    }
                } else {
                    ui.fill_circle(0., 0., size / vp.2 as f32 * 2., color);
                    guard.1 = true;
                }
                gl.flush();
                gl.quad_gl.render_pass(old_pass);
                gl.quad_gl.viewport(Some(vp));
            }
        });
        if let JudgeLineKind::Paint(_, state) = &self.kind {
            let guard = state.borrow();
            if guard.1 {
                let tex = &guard.0.as_ref().unwrap().texture;
                let top = 1. / res.aspect_ratio;
                draw_texture_ex(
                    tex,
                    -1.,
                    -top,
                    WHITE,
                    DrawTextureParams {
                        dest_size: Some(vec2(2., top * 2.)),
                        ..Default::default()
                    },
                );
            }
        }
        res.note_buffer.borrow_mut().append(&buffer.notes);
        std::mem::swap(&mut *self.ctrl_obj.borrow_mut(), &mut buffer.ctrl);
        if buffer.bpm_queried {
            bpm_list.cursor = buffer.bpm.cursor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_scale_keeps_geometry_and_thickness_defaults() {
        let mut visual = LineVisual {
            model: Matrix::new_translation(&Vector::new(2., -3.)),
            ..Default::default()
        };
        let mut object = Object::default();
        object.scale.0 = AnimFloat::fixed(-1.5);
        for y in [None, Some(1.), Some(0.5)] {
            object.scale.1 = y.map(AnimFloat::fixed).unwrap_or_default();
            visual.set_scale(&object);
            assert_eq!(visual.scaled_model, visual.model * object.now_scale(Vector::zeros()));
            assert_eq!(visual.scaled, y != Some(1.));
        }
    }

    #[test]
    fn side_ranges_preserve_speed_groups_and_unsorted_complex_fallback() {
        let note = |above, fake, speed| Note {
            object: Object::default(),
            kind: super::super::NoteKind::Click,
            hitsound: super::super::HitSound::None,
            time: 0.,
            height: 0.,
            speed,
            color: WHITE,
            fx_color: None,
            judge_area: 1.,
            above,
            multiple_hint: false,
            fake,
            judge: JudgeStatus::NotJudged,
        };
        let mut notes = [
            note(false, true, 1.),
            note(true, true, 1.),
            note(true, false, 1.),
            note(true, false, 1.),
            note(true, false, 2.),
            note(false, false, 2.),
        ];
        let mut cache = JudgeLineCache::new(&mut notes);
        assert_eq!(cache.side(true), (0..1, &[2..4, 4..5][..]));
        assert_eq!(cache.side(false), (1..2, std::slice::from_ref(&(5..6))));
        notes.swap(0, 1);
        cache.reset(&notes);
        assert!(!cache.not_plain_grouped);
        assert_eq!(cache.side(true).0, 0..2);
        assert_eq!(cache.side(false).0, 0..2);
    }
}
