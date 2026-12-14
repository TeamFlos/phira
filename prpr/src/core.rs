//! Core module for prpr, submodules:
//!   - [crate::core::anim]
//!   - [crate::core::chart]
//!   - [crate::core::effect]
//!   - [crate::core::line]
//!   - [crate::core::note]
//!   - [crate::core::object]
//!   - [crate::core::render]
//!   - [crate::core::resource]
//!   - [crate::core::smooth]
//!   - [crate::core::tween]

pub use macroquad::color::Color;

pub const NOTE_WIDTH_RATIO_BASE: f64 = 0.13175016;
pub const HEIGHT_RATIO: f64 = 0.83175;

pub const EPS: f64 = 1e-5;

pub type Point = nalgebra::Point2<f32>;
pub type Vector = nalgebra::Vector2<f32>;
pub type Matrix = nalgebra::Matrix3<f32>;

mod anim;
pub use anim::{Anim, AnimFloat, AnimVector, Keyframe};

mod chart;
pub use chart::{Chart, ChartExtra, ChartSettings, HitSoundMap};

mod effect;
pub use effect::{Effect, Uniform};

mod line;
pub use line::{GifFrames, JudgeLine, JudgeLineCache, JudgeLineKind, UIElement};

mod note;
use macroquad::prelude::set_pc_assets_folder;
pub use note::{BadNote, HitSound, Note, NoteKind, RenderConfig};

mod object;
pub use object::{CtrlObject, Object};

mod render;
pub use render::MSRenderTarget;

mod resource;
pub use resource::{NoteStyle, ParticleEmitter, ResPackInfo, Resource, ResourcePack, BUFFER_SIZE, DPI_VALUE, MAX_SIZE};

mod smooth;
pub use smooth::Smooth;

mod tween;
pub use tween::{
    easing_from, BezierTween, ClampedTween, GeneralIntTween, IntClampedTween, IntStaticTween, StaticTween, TweenFunction, TweenId, TweenMajor,
    TweenMinor, Tweenable, TWEEN_FUNCTIONS,
};

#[cfg(feature = "video")]
mod video;
#[cfg(feature = "video")]
pub use prpr_avc::demux_audio;
#[cfg(feature = "video")]
pub use video::{Video, VideoAttach};

use crate::ui::TextPainter;
use std::{cell::RefCell, sync::Arc};

thread_local! {
    pub static PGR_FONT: RefCell<Option<TextPainter>> = RefCell::default();
    pub static BOLD_FONT: RefCell<Option<TextPainter>> = RefCell::default();
}

pub fn init_assets() {
    #[cfg(not(target_env = "ohos"))]
    if let Ok(mut exe) = std::env::current_exe() {
        while exe.pop() {
            if exe.join("assets").exists() {
                std::env::set_current_dir(exe).unwrap();
                break;
            }
        }
    }
    #[cfg(target_env = "ohos")]
    let _ = std::env::set_current_dir("/data/storage/el1/bundle/entry/resources/resfile/");
    set_pc_assets_folder("assets");
}

#[derive(serde::Deserialize)]
/// `(i, n, d)`: `i + n / d`
pub struct Triple(i32, u32, u32);
impl Default for Triple {
    fn default() -> Self {
        Self(0, 0, 1)
    }
}

impl Triple {
    pub fn beats(&self) -> f64 {
        self.0 as f64 + self.1 as f64 / self.2 as f64
    }
}

#[derive(Clone, Default)] // the default is a dummy
pub struct BpmList {
    /// Immutable (beats, time in seconds, bpm) shared by independent query cursors.
    elements: Arc<[(f64, f64, f64)]>,
    cursor: usize,
    serial_only: bool,
}

impl BpmList {
    pub(crate) fn supports_parallel_queries(&self) -> bool {
        !self.serial_only
    }

    /// Create a new BpmList from a list of (beats, bpm) pairs
    ///
    /// Basically just calculate the time for each pair(key frame)
    pub fn new(ranges: Vec<(f64, f64)>) -> Self {
        let mut elements: Vec<(f64, f64, f64)> = Vec::with_capacity(ranges.len());
        let mut time = 0.;
        let mut serial_only = false;
        for (beats, bpm) in ranges {
            if let Some(&(prev_beats, prev_time, prev_bpm)) = elements.last() {
                time += (beats - prev_beats) * (60. / prev_bpm);
                serial_only |= beats < prev_beats || time < prev_time;
            }
            // Malformed ranges can depend on traversal history.
            serial_only |= !beats.is_finite() || !time.is_finite() || !bpm.is_finite() || bpm <= 0.;
            elements.push((beats, time, bpm));
        }
        Self {
            elements: elements.into(),
            cursor: 0,
            serial_only,
        }
    }

    #[inline]
    fn seek(&mut self, value: f64, key: impl Fn(&(f64, f64, f64)) -> f64) -> (f64, f64, f64) {
        while let Some(next) = self.elements.get(self.cursor + 1) {
            if key(next) > value {
                break;
            }
            self.cursor += 1;
        }
        while self.cursor != 0 && key(&self.elements[self.cursor]) > value {
            self.cursor -= 1;
        }
        self.elements[self.cursor]
    }

    /// Get the time in seconds for a given beat.
    pub fn time_beats(&mut self, beats: f64) -> f64 {
        let (start_beats, time, bpm) = self.seek(beats, |entry| entry.0);
        time + (beats - start_beats) * (60. / bpm)
    }

    /// Get the time in seconds for a given `i + n / d`
    pub fn time(&mut self, triple: &Triple) -> f64 {
        self.time_beats(triple.beats())
    }

    /// Get the beat coordinate for a given time in seconds
    pub fn beat(&mut self, time: f64) -> f64 {
        let (beats, start_time, bpm) = self.seek(time, |entry| entry.1);
        beats + (time - start_time) / (60. / bpm)
    }
}

#[cfg(test)]
mod bpm_tests {
    use super::*;

    #[test]
    fn cursors_share_ranges_but_seek_independently_across_ties() {
        let mut bpm = BpmList::new(vec![(0., 120.), (4., 60.), (4., 240.)]);
        assert!(bpm.supports_parallel_queries());
        let mut other = bpm.clone();
        assert!(Arc::ptr_eq(&bpm.elements, &other.elements));
        assert_eq!(bpm.time_beats(6.), 2.5);
        assert_eq!(other.cursor, 0);
        assert_eq!(other.beat(2.5), 6.);
        assert_eq!(bpm.beat(1.), 2.);
        assert_eq!(other.time_beats(1.), 0.5);
    }

    #[test]
    fn invalid_ranges_stay_serial() {
        for entry in [(-1., 120.), (1., 0.), (1., -2.), (f64::NAN, 120.), (1., f64::INFINITY)] {
            assert!(!BpmList::new(vec![(0., 120.), entry]).supports_parallel_queries());
        }
        assert!(!BpmList::new(vec![(0., f64::MIN_POSITIVE), (1., 120.)]).supports_parallel_queries());
    }
}
