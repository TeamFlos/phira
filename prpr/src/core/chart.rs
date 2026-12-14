use super::{line::LineRenderBuffer, note::RenderFrame};
use super::{BpmList, Effect, JudgeLine, JudgeLineKind, Matrix, Resource, UIElement, Vector};
use crate::{core::Object, fs::FileSystem, judge::JudgeStatus, ui::Ui};
use anyhow::{Context, Result};
use macroquad::prelude::*;
use nalgebra::Rotation2;
#[cfg(not(target_arch = "wasm32"))]
use once_cell::sync::Lazy;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use sasa::AudioClip;
use std::{cell::RefCell, collections::HashMap};

// Share one bounded pool between animation updates and CPU render preparation.
// GPU handles, Resource effects and submission stay on the main thread.
#[cfg(not(target_arch = "wasm32"))]
static RENDER_POOL: Lazy<rayon::ThreadPool> = Lazy::new(|| {
    rayon::ThreadPoolBuilder::new()
        .num_threads(num_cpus::get_physical().max(1).min(num_cpus::get().max(1)))
        .thread_name(|id| format!("chart-render-{id}"))
        .use_current_thread()
        .build()
        .expect("failed to create chart render pool")
});

#[derive(Default)]
pub struct ChartExtra {
    pub effects: Vec<Effect>,
    pub global_effects: Vec<Effect>,
    #[cfg(feature = "video")]
    pub videos: Vec<(super::Video, Option<super::VideoAttach>)>,
}

#[derive(Default)]
pub struct ChartSettings {
    pub pe_alpha_extension: bool,
    pub hold_partial_cover: bool,
}

pub type HitSoundMap = HashMap<String, AudioClip>;

#[derive(Default, PartialEq)]
struct LineTransformInput {
    parent: Option<usize>,
    rot_with_parent: bool,
    rotation: u32,
    translation: [u32; 2],
}

#[derive(Clone, Copy)]
struct LineTransform {
    rot: f32,
    rotation: Rotation2<f32>,
    position: Vector,
    matrix: Matrix,
}

#[derive(Default)]
struct LineTransformCache {
    nodes: Vec<usize>,
    inputs: Vec<LineTransformInput>,
    entries: Vec<LineTransform>,
    aspect_bits: Option<u32>,
}

impl LineTransformCache {
    fn rebuild_order(&mut self) {
        let mut visits = vec![0u8; self.inputs.len()];
        let mut path = Vec::new();
        self.nodes.clear();
        for start in 0..self.inputs.len() {
            let mut node = start;
            loop {
                match visits[node] {
                    2 => break,
                    1 => panic!("Cyclic judge line parent relation at line {node}"),
                    _ => {}
                }
                visits[node] = 1;
                path.push(node);
                match self.inputs[node].parent {
                    Some(parent) => node = parent,
                    None => break,
                }
            }
            while let Some(visited) = path.pop() {
                visits[visited] = 2;
                self.nodes.push(visited);
            }
        }
        self.entries.resize(
            self.inputs.len(),
            LineTransform {
                rot: 0.,
                rotation: Rotation2::new(0.),
                position: Vector::zeros(),
                matrix: Matrix::identity(),
            },
        );
        self.aspect_bits = None;
    }

    fn evaluate(&mut self, aspect: f32) {
        self.aspect_bits = Some(aspect.to_bits());
        let entries = &mut self.entries;
        let inputs = &self.inputs;
        for &index in &self.nodes {
            let input = &inputs[index];
            let local = Vector::new(f32::from_bits(input.translation[0]), f32::from_bits(input.translation[1]) / aspect);
            let parent = input.parent.map(|parent| entries[parent]);
            let rot = match parent {
                Some(parent) if input.rot_with_parent => f32::from_bits(input.rotation) + parent.rot,
                _ => f32::from_bits(input.rotation),
            };
            let position = match parent {
                Some(parent) => parent.position + parent.rotation * local,
                None => local,
            };
            let rotation = Rotation2::new(rot.to_radians());
            entries[index] = LineTransform {
                rot,
                rotation,
                position,
                matrix: rotation.to_homogeneous().append_translation(&position),
            };
        }
    }

    fn refresh(&mut self, lines: &[JudgeLine], aspect: f32, prepared: &[super::line::LineLocalTransform], time: f64) {
        let mut structure_changed = self.inputs.len() != lines.len();
        self.inputs.resize_with(lines.len(), LineTransformInput::default);
        let mut changed = self.aspect_bits != Some(aspect.to_bits());
        for (index, (input, line)) in self.inputs.iter_mut().zip(lines).enumerate() {
            let parent = line.parent.filter(|&parent| parent < lines.len());
            structure_changed |= input.parent != parent;
            let local = prepared.get(index).filter(|local| local.time == time);
            let translation = local.map_or_else(|| line.object.translation.now(), |local| local.translation);
            let next = LineTransformInput {
                parent,
                rot_with_parent: line.rot_with_parent,
                rotation: local.map_or_else(|| line.object.rotation.now(), |local| local.rotation).to_bits(),
                translation: [translation.x.to_bits(), translation.y.to_bits()],
            };
            if *input != next {
                changed = true;
                *input = next;
            }
        }
        if structure_changed {
            self.rebuild_order();
        }
        if structure_changed || changed {
            self.evaluate(aspect);
        }
    }
}

fn zero_alpha_line_cull(res: &Resource) -> bool {
    if res.config.sample_count != 1 || res.chart_target.is_some() || res.camera.render_target.is_some() {
        return false;
    }
    default_target_is_rgba8_unorm()
}

#[cfg(all(not(target_arch = "wasm32"), any(windows, all(target_os = "linux", not(target_env = "ohos")))))]
fn default_target_is_rgba8_unorm() -> bool {
    unsafe { get_internal_gl() }
        .quad_context
        .vulkan_context()
        .is_some_and(|context| context.surface_format_is_rgba8_unorm())
}

#[cfg(not(all(not(target_arch = "wasm32"), any(windows, all(target_os = "linux", not(target_env = "ohos"))))))]
fn default_target_is_rgba8_unorm() -> bool {
    false
}

pub struct Chart {
    pub offset: f32,
    pub lines: Vec<JudgeLine>,
    pub bpm_list: RefCell<BpmList>,

    pub settings: ChartSettings,
    pub extra: ChartExtra,

    /// Line order according to z-index, lines with attach_ui will be removed from this list
    ///
    /// Store the index of the line in z-index ascending order
    pub order: Vec<usize>,
    /// TODO: docs from RPE
    pub attach_ui: [Option<usize>; 7],

    pub hitsounds: HitSoundMap,
    render_buffers: RefCell<Vec<LineRenderBuffer>>,
    line_transforms: RefCell<LineTransformCache>,
    line_animations: Vec<super::line::LineLocalTransform>,
}

impl Chart {
    pub fn new(offset: f32, lines: Vec<JudgeLine>, bpm_list: BpmList, settings: ChartSettings, extra: ChartExtra, hitsounds: HitSoundMap) -> Self {
        let mut attach_ui = [None; 7];
        let mut order = (0..lines.len())
            .filter(|it| {
                if let Some(element) = lines[*it].attach_ui {
                    attach_ui[element as usize - 1] = Some(*it);
                    false
                } else {
                    true
                }
            })
            .collect::<Vec<_>>();
        order.sort_unstable_by_key(|&id| (lines[id].z_index, id));
        Self {
            offset,
            lines,
            bpm_list: RefCell::new(bpm_list),
            settings,
            extra,

            order,
            attach_ui,

            hitsounds,
            render_buffers: RefCell::new(Vec::new()),
            line_transforms: RefCell::default(),
            line_animations: Vec::new(),
        }
    }

    fn attached_ui_rotation(&self, id: usize, rotation_point: Vector) -> Matrix {
        let rotation = self.lines[id].fetch_rot(&self.lines);
        Object::new_rotation_wrt_point(Rotation2::new(-rotation.to_radians()), rotation_point)
    }

    #[inline]
    pub fn with_element<R>(
        &self,
        ui: &mut Ui,
        res: &Resource,
        element: UIElement,
        scale_point: Option<(f32, f32)>,
        rotation_point: (f32, f32),
        f: impl FnOnce(&mut Ui, Color) -> R,
    ) -> R {
        let scale_point = scale_point.unwrap_or(rotation_point);
        if let Some(id) = self.attach_ui[element as usize - 1] {
            let lines = &self.lines;
            let line = &lines[id];
            let obj = &line.object;
            let mut tr = line.fetch_pos(res, lines);
            tr.y = -tr.y;
            let color = self.lines[id].color.now_opt().unwrap_or(WHITE);
            let scale = obj.now_scale(Vector::new(scale_point.0, scale_point.1));
            let ro = self.attached_ui_rotation(id, Vector::new(rotation_point.0, rotation_point.1));
            ui.with(Matrix::new_translation(&tr) * ro * scale, |ui| ui.alpha(obj.now_alpha().max(0.), |ui| f(ui, color)))
        } else {
            f(ui, WHITE)
        }
    }

    pub async fn load_textures(&mut self, fs: &mut dyn FileSystem) -> Result<()> {
        for line in &mut self.lines {
            if let JudgeLineKind::Texture(tex, path) = &mut line.kind {
                *tex = image::load_from_memory(&fs.load_file(path).await.with_context(|| format!("failed to load illustration {path}"))?)?.into();
            }
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        self.line_transforms.get_mut().aspect_bits = None;
        for line in &mut self.lines {
            for note in &mut line.notes {
                note.judge = JudgeStatus::NotJudged;
            }
            line.cache.reset(&line.notes);
        }
        #[cfg(feature = "video")]
        for (video, _) in &mut self.extra.videos {
            if let Err(err) = video.reset() {
                use crate::parse::{ptl, L10N_LOCAL};
                crate::scene::show_error(err.context(ptl!("video-load-failed", "path" => video.video_file.path().to_string_lossy())));
            }
        }
    }

    pub fn update(&mut self, res: &mut Resource) {
        let time = res.time;
        self.line_animations.resize(self.lines.len(), super::line::LineLocalTransform::default());
        #[cfg(not(target_arch = "wasm32"))]
        let parallel = RENDER_POOL.current_num_threads() > 1 && {
            let mut pending = 0;
            self.lines.iter().any(|line| {
                pending += line.pending_updates();
                pending >= 1024
            })
        };
        #[cfg(target_arch = "wasm32")]
        let parallel = false;
        if parallel {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let (lines, animations) = (&mut self.lines, &mut self.line_animations);
                RENDER_POOL.install(|| {
                    lines
                        .par_iter_mut()
                        .zip(animations.par_iter_mut())
                        .with_min_len(16)
                        .for_each(|(line, animation)| {
                            *animation = line.prepare_update(time, true);
                        });
                });
            }
        } else {
            for (line, local) in self.lines.iter_mut().zip(&mut self.line_animations) {
                *local = line.prepare_update(time, false);
            }
        }
        let transforms = self.line_transforms.get_mut();
        transforms.refresh(&self.lines, res.aspect_ratio, &self.line_animations, time);
        for (line, transform) in self.lines.iter_mut().zip(&transforms.entries) {
            line.finish_update(res, transform.matrix, transform.rot);
        }
        for effect in &mut self.extra.effects {
            effect.update(res);
        }
        #[cfg(feature = "video")]
        for (video, _) in &mut self.extra.videos {
            if let Err(err) = video.update(res.time) {
                tracing::warn!("video error: {err:?}");
            }
        }
    }

    pub fn render(&self, ui: &mut Ui, res: &mut Resource) {
        #[cfg(feature = "video")]
        for (video, attach) in &self.extra.videos {
            if let Some(attach) = attach {
                let line = &self.lines[attach.line];
                let color = line.color.now_opt().unwrap_or(res.judge_line_color);
                let mat = line.object.now(res);
                res.apply_model_of(&mat, |res| {
                    video.render(res.time, res.aspect_ratio, color);
                });
            } else {
                video.render(res.time, res.aspect_ratio, WHITE);
            }
        }
        let cull_zero_alpha = zero_alpha_line_cull(res);
        let flip_x = res.config.flip_x();
        let flip_matrix = Matrix::new_nonuniform_scaling(&Vector::new(if flip_x { -1. } else { 1. }, -1.));
        let mut buffers = self.render_buffers.borrow_mut();
        buffers.resize_with(self.order.len(), LineRenderBuffer::default);
        let mut bpm_list = self.bpm_list.borrow_mut();
        let mut transforms = self.line_transforms.borrow_mut();
        transforms.refresh(&self.lines, res.aspect_ratio, &self.line_animations, res.time);
        let entries = &transforms.entries;
        let frame = RenderFrame::new(res);
        #[cfg(not(target_arch = "wasm32"))]
        let parallel = RENDER_POOL.current_num_threads() > 1 && self.order.len() > 1 && bpm_list.supports_parallel_queries();
        #[cfg(target_arch = "wasm32")]
        let parallel = false;
        #[cfg(not(target_arch = "wasm32"))]
        if parallel {
            let bpm = &*bpm_list;
            let settings = &self.settings;
            let workers = super::note::scheduler::NoteWorkers::capture(RENDER_POOL.current_num_threads());
            let tasks: Vec<_> = self
                .order
                .iter()
                .zip(buffers.iter_mut())
                .map(|(&id, buffer)| (self.lines[id].render_task(res, entries[id].matrix, buffer), buffer))
                .collect();
            RENDER_POOL.install(|| {
                tasks.into_par_iter().with_max_len(1).for_each(|(task, buffer)| {
                    task.prepare(buffer, &frame, bpm, settings, Some(&workers));
                });
            });
        }
        // apply_model_of changes only the GPU stack. Serial CPU preparation
        // still sees the unflipped model and the preceding line's BPM cursor.
        res.apply_model_of(&flip_matrix, |res| {
            for (&id, buffer) in self.order.iter().zip(buffers.iter_mut()) {
                let line = &self.lines[id];
                if !parallel {
                    line.render_task(res, entries[id].matrix, buffer).prepare(
                        buffer,
                        &frame,
                        &bpm_list,
                        &self.settings,
                        #[cfg(not(target_arch = "wasm32"))]
                        None,
                    );
                }
                line.render_prepared(ui, res, &mut bpm_list, id, cull_zero_alpha, buffer);
            }
            drop(bpm_list);
            res.note_buffer.borrow_mut().draw_all();
            if res.config.sample_count > 1 {
                unsafe { get_internal_gl() }.flush();
                if let Some(target) = &res.chart_target {
                    target.blit();
                }
            }
            if !res.no_effect && !self.extra.effects.is_empty() {
                let render = |res: &mut Resource| {
                    for effect in &self.extra.effects {
                        effect.render(res);
                    }
                };
                if flip_x {
                    res.apply_model_of(&Matrix::identity().append_nonuniform_scaling(&Vector::new(-1., 1.)), render);
                } else {
                    render(res);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_follow_parent_order_and_aspect_after_reparenting() {
        let mut cache = LineTransformCache {
            inputs: vec![
                LineTransformInput {
                    parent: Some(1),
                    rot_with_parent: true,
                    translation: [1f32.to_bits(), 0],
                    ..Default::default()
                },
                LineTransformInput {
                    rotation: 90f32.to_bits(),
                    translation: [0, 2f32.to_bits()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        cache.rebuild_order();
        cache.evaluate(2.);
        assert_eq!(cache.nodes, [1, 0]);
        assert_eq!(cache.entries[0].rot, 90.);
        assert!((cache.entries[0].position - Vector::new(0., 2.)).norm() < 1e-6);
        cache.inputs[0].parent = None;
        cache.inputs[1].parent = Some(0);
        cache.rebuild_order();
        cache.evaluate(1.);
        assert_eq!(cache.nodes, [0, 1]);
        assert_eq!(cache.entries[1].position, Vector::new(1., 2.));
    }
}
