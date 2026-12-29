use super::{screen_quad_scalar, BpmList, JudgeStatus, Matrix, Note, NoteKind, NoteRenderContext, Point, RenderConfig, RenderFrame};
use std::simd::{cmp::SimdPartialOrd, f32x4, f64x4, num::SimdFloat, Mask};

const PRESERVE_SUBNORMALS: bool = !cfg!(any(target_arch = "arm", target_arch = "powerpc", target_arch = "powerpc64"));

/// Keep the three fixed matrix columns in SIMD registers. The addition order
/// matches nalgebra's column accumulation, including the homogeneous row.
#[inline]
pub(super) fn compose_model(left: &Matrix, right: &Matrix) -> Matrix {
    if !PRESERVE_SUBNORMALS {
        return left * right;
    }
    let a = f32x4::from_array([left[(0, 0)], left[(1, 0)], left[(2, 0)], 0.]);
    let b = f32x4::from_array([left[(0, 1)], left[(1, 1)], left[(2, 1)], 0.]);
    let c = f32x4::from_array([left[(0, 2)], left[(1, 2)], left[(2, 2)], 0.]);
    let column =
        |index| (c * f32x4::splat(right[(2, index)]) + (b * f32x4::splat(right[(1, index)]) + a * f32x4::splat(right[(0, index)]))).to_array();
    let x = column(0);
    let y = column(1);
    let z = column(2);
    Matrix::new(x[0], y[0], z[0], x[1], y[1], z[1], x[2], y[2], z[2])
}

fn is_affine(model: &Matrix) -> bool {
    model[(2, 0)] == 0. && model[(2, 1)] == 0. && model[(2, 2)] == 1.
}

#[inline]
pub(super) fn screen_quad(model: &Matrix, points: [Point; 4]) -> Option<[Point; 4]> {
    if !PRESERVE_SUBNORMALS || !is_affine(model) {
        return screen_quad_scalar(model, points);
    }
    let [a, b, c, d] = points;
    let x = f32x4::from_array([a.x, b.x, c.x, d.x]);
    let y = f32x4::from_array([a.y, b.y, c.y, d.y]);
    if !(x.is_finite() & y.is_finite()).all() {
        return screen_quad_scalar(model, points);
    }
    let transform = |axis| x * f32x4::splat(model[(axis, 0)]) + y * f32x4::splat(model[(axis, 1)]) + f32x4::splat(model[(axis, 2)]);
    let x = transform(0);
    let y = transform(1);
    let outside = |pos: f32x4| pos.simd_gt(f32x4::splat(1.)).all() || pos.simd_lt(f32x4::splat(-1.)).all();
    if outside(x) || outside(y) {
        return None;
    }
    if (x.is_nan() | y.is_nan()).any() {
        return screen_quad_scalar(model, points);
    }
    let (first, last) = x.interleave(y);
    let [x0, y0, x1, y1] = first.to_array();
    let [x2, y2, x3, y3] = last.to_array();
    Some([Point::new(x0, y0), Point::new(x1, y1), Point::new(x2, y2), Point::new(x3, y3)])
}

/// Fixed note transforms in contiguous streams for SIMD culling. Rebuilt with
/// the judge-line cache after edits or reset; time-varying transforms fall back
/// to the live animation values. Resource-pack extents remain frame-dependent.
#[derive(Clone, Default)]
pub(crate) struct PlainNoteCache {
    x: Vec<f32>,
    y: Vec<f32>,
    scale_x: Vec<f32>,
    scale_y: Vec<f32>,
    height: Vec<f64>,
    valid: Vec<bool>,
}

impl PlainNoteCache {
    pub(crate) fn new(notes: &[Note]) -> Self {
        let constant = |anim: &super::super::AnimFloat| anim.keyframes.len() <= 1 && anim.next.is_none();
        let mut cache = Self {
            x: Vec::with_capacity(notes.len()),
            y: Vec::with_capacity(notes.len()),
            scale_x: Vec::with_capacity(notes.len()),
            scale_y: Vec::with_capacity(notes.len()),
            height: Vec::with_capacity(notes.len()),
            valid: Vec::with_capacity(notes.len()),
        };
        for note in notes {
            let valid = !matches!(note.kind, NoteKind::Hold { .. })
                && note.object.rotation.is_default()
                && constant(&note.object.translation.0)
                && constant(&note.object.translation.1)
                && constant(&note.object.scale.0)
                && constant(&note.object.scale.1);
            let (x, y, scale_x, scale_y) = if valid {
                (
                    note.object.translation.0.now(),
                    note.object.translation.1.now(),
                    note.object.scale.0.now_opt().unwrap_or(1.),
                    note.object.scale.1.now_opt().unwrap_or(1.),
                )
            } else {
                (0., 0., 0., 0.)
            };
            cache.x.push(x);
            cache.y.push(y);
            cache.scale_x.push(scale_x);
            cache.scale_y.push(scale_y);
            cache.height.push(note.height);
            cache.valid.push(valid);
        }
        cache
    }
}

pub(crate) struct PlainNoteCuller {
    aspect: f32,
    uniform_scale: bool,
    double_hint: bool,
    half_width: [f32; 2],
    half_height: [[f32; 4]; 2],
}

struct Projection {
    from_x: f32,
    from_y: f32,
    offset: f32,
}

impl Projection {
    fn from_model(model: &Matrix) -> Option<Self> {
        if !is_affine(model) || !model.iter().all(|value| value.is_finite()) {
            return None;
        }
        let axis = usize::from(model[(1, 1)].abs() >= model[(0, 1)].abs());
        Some(Self {
            from_x: model[(axis, 0)],
            from_y: model[(axis, 1)],
            offset: model[(axis, 2)],
        })
    }
}

#[derive(Default)]
struct Lane {
    x: f32,
    y: f32,
    x_scale: f32,
    y_scale: f32,
    half_width: f32,
    half_height: f32,
    can_cull: bool,
}

impl PlainNoteCuller {
    pub(crate) fn new(frame: &RenderFrame) -> Option<Self> {
        let aspect = frame.aspect_ratio;
        if !PRESERVE_SUBNORMALS || !aspect.is_finite() || aspect <= 0. {
            return None;
        }
        let half_width = [frame.note_scale(false), frame.note_scale(true)];
        let half_height = [0, 1].map(|hint| {
            let style = &frame.styles[hint];
            let width = half_width[hint];
            [
                0.,
                style.drag.height() * width / style.drag.width(),
                style.click.height() * width / style.click.width(),
                style.flick.height() * width / style.flick.width(),
            ]
        });
        let valid_extent = |value: &f32| *value >= 0. && (*value * 2.).is_finite();
        if !half_width.iter().all(valid_extent) || !half_height.iter().flatten().all(valid_extent) {
            return None;
        }
        Some(Self {
            aspect,
            uniform_scale: frame.note_uniform_scale,
            double_hint: frame.double_hint,
            half_width,
            half_height,
        })
    }

    fn lane(&self, note: &Note) -> Lane {
        if matches!(note.kind, NoteKind::Hold { .. }) || !note.object.rotation.is_default() {
            return Lane::default();
        }
        let hint = usize::from(self.double_hint && note.multiple_hint);
        Lane {
            x: note.object.translation.0.now(),
            y: note.object.translation.1.now(),
            x_scale: note.object.scale.0.now_opt().unwrap_or(1.),
            y_scale: if self.uniform_scale {
                note.object.scale.1.now_opt().unwrap_or(1.)
            } else {
                1.
            },
            half_width: self.half_width[hint],
            half_height: self.half_height[hint][note.kind.order() as usize],
            can_cull: true,
        }
    }

    /// The caller supplies one cached speed range, with its side transform
    /// already applied. Chunking retains the range's four-note boundaries.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_group(
        &self,
        notes: &[Note],
        cache: &PlainNoteCache,
        first: usize,
        limit: Option<f64>,
        context: &mut NoteRenderContext,
        config: &mut RenderConfig,
        bpm: &mut BpmList,
    ) -> bool {
        let speed = notes[0].speed;
        if !speed.is_finite() || notes.len() < 8 {
            return false;
        }
        let Some(projection) = Projection::from_model(&context.model) else {
            return false;
        };
        let speed = f64x4::splat(speed);
        let aspect = f64x4::splat(f64::from(self.aspect));
        let line_height = (f64x4::splat(config.line_height) / aspect) * speed;
        // Screen culling is skipped only on the aggressive height-window path.
        // Without a height window, keep culling even in aggressive mode.
        let skip_cull = context.frame.aggressive && limit.is_some();
        let mut rest = notes;
        let mut offset = first;
        let mut processed = 0;
        let mut stopped = false;
        while let Some((batch, tail)) = rest.split_first_chunk::<4>() {
            if let Some(limit) = limit {
                let window = batch
                    .iter()
                    .position(|note| note.height - config.line_height + note.object.translation.1.now() as f64 > limit)
                    .unwrap_or(4);
                if window == 0 {
                    stopped = true;
                    break;
                }
                if window < 4 {
                    for note in &batch[..window] {
                        note.render_prepared(context, config, bpm);
                    }
                    processed += window;
                    stopped = true;
                    break;
                }
            }
            let mut draw = if skip_cull {
                0b1111
            } else {
                self.visible(batch, &projection, line_height, speed, cache, offset)
            };
            while draw != 0 {
                let index = draw.trailing_zeros() as usize;
                batch[index].render_prepared(context, config, bpm);
                draw &= draw - 1;
            }
            rest = tail;
            offset += 4;
            processed += 4;
        }

        if let Some(note) = notes[..processed]
            .iter()
            .rev()
            .find(|note| !matches!(note.judge, JudgeStatus::Judged) || matches!(note.kind, NoteKind::Hold { .. }))
        {
            note.init_ctrl_obj(config.ctrl_obj, config.line_height);
        }
        if !stopped {
            for note in rest {
                if limit.is_some_and(|limit| note.height - config.line_height + note.object.translation.1.now() as f64 > limit) {
                    break;
                }
                note.render_prepared(context, config, bpm);
            }
        }
        true
    }

    #[inline]
    fn visible(&self, notes: &[Note; 4], projection: &Projection, line_height: f64x4, speed: f64x4, cache: &PlainNoteCache, first: usize) -> u32 {
        let (x, y, x_scale, y_scale, half_width, half_height, can_cull, height) = if cache.valid[first..first + 4].iter().all(|&valid| valid) {
            let hint: [usize; 4] = std::array::from_fn(|i| usize::from(self.double_hint && notes[i].multiple_hint));
            (
                f32x4::from_slice(&cache.x[first..]),
                f32x4::from_slice(&cache.y[first..]),
                f32x4::from_slice(&cache.scale_x[first..]),
                if self.uniform_scale {
                    f32x4::from_slice(&cache.scale_y[first..])
                } else {
                    f32x4::splat(1.)
                },
                f32x4::from_array(hint.map(|hint| self.half_width[hint])),
                f32x4::from_array(std::array::from_fn(|i| self.half_height[hint[i]][notes[i].kind.order() as usize])),
                Mask::<i32, 4>::splat(true),
                f64x4::from_slice(&cache.height[first..]),
            )
        } else {
            let notes = notes.each_ref();
            let lanes = notes.map(|note| self.lane(note));
            let lanes = lanes.each_ref();
            (
                f32x4::from_array(lanes.map(|lane| lane.x)),
                f32x4::from_array(lanes.map(|lane| lane.y)),
                f32x4::from_array(lanes.map(|lane| lane.x_scale)),
                f32x4::from_array(lanes.map(|lane| lane.y_scale)),
                f32x4::from_array(lanes.map(|lane| lane.half_width)),
                f32x4::from_array(lanes.map(|lane| lane.half_height)),
                Mask::<i32, 4>::from_array(lanes.map(|lane| lane.can_cull)),
                f64x4::from_array(notes.map(|note| note.height)),
            )
        };
        let aspect = f64x4::splat(f64::from(self.aspect));
        let base: f32x4 = ((height / aspect) * speed - line_height).cast();
        let aspect = f32x4::splat(self.aspect);
        let tr_y = y / aspect + base;
        let incline_input = base * aspect + y;

        let from_x = f32x4::splat(projection.from_x);
        let from_y = f32x4::splat(projection.from_y);
        let center = from_x * x + from_y * tr_y + f32x4::splat(projection.offset);
        let radius = (from_x * x_scale).abs() * half_width + (from_y * y_scale).abs() * half_height;
        let min = center - radius;
        let max = center + radius;
        let valid = incline_input.is_finite() & min.is_finite() & max.is_finite();
        let outside = min.simd_gt(f32x4::splat(1.)) | max.simd_lt(f32x4::splat(-1.));
        (!(can_cull & valid & outside)).to_bitmask() as u32
    }
}
