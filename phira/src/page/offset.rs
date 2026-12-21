prpr_l10n::tl_file!("cali");

use std::borrow::Cow;

use super::{Page, SharedState};
use crate::{get_data, get_data_mut, save_data};
use anyhow::{Context, Result};
use macroquad::prelude::*;
use prpr::{
    core::{ParticleEmitter, ResourcePack, NOTE_WIDTH_RATIO_BASE},
    ext::{create_audio_manger, semi_black, RectExt, SafeTexture, ScaleType},
    judge::get_uptime,
    scene::show_message,
    time::TimeManager,
    ui::{DRectButton, Slider, Ui},
};
use sasa::{AudioClip, AudioManager, Music, MusicParams, PlaySfxParams, Sfx};

const CALIBRATION_PERIOD: f64 = 2.;
const CALIBRATION_BEAT: f64 = 1.;
const MAX_OFFSET: f32 = 0.5;
const TAP_COUNT: usize = 5;

#[derive(Default)]
struct TapCalibration {
    samples: Vec<f32>,
    last_beat: Option<f64>,
}

impl TapCalibration {
    fn record(&mut self, music_time: f64, real_time: f64) -> Option<f32> {
        let offset = music_time.rem_euclid(CALIBRATION_PERIOD) - CALIBRATION_BEAT;
        if offset.abs() > MAX_OFFSET as f64 {
            return None;
        }

        // Taps targeting the same beat must only contribute one sample, even
        // when several fingers are used or the music clock is corrected.
        let beat = real_time - offset;
        if self.last_beat.is_some_and(|last| beat - last < CALIBRATION_PERIOD / 2.) {
            return None;
        }
        self.last_beat = Some(beat);
        self.samples.push(offset as f32);
        if self.samples.len() == TAP_COUNT {
            self.samples.sort_by(f32::total_cmp);
            // A median is less sensitive to an occasional early or late tap.
            return Some(self.samples[TAP_COUNT / 2]);
        }
        None
    }
}

pub struct OffsetPage {
    _audio: AudioManager,
    cali: Music,
    cali_hit: Sfx,

    tm: TimeManager,
    cali_last: bool,

    click: SafeTexture,
    _hit_fx: SafeTexture,
    emitter: ParticleEmitter,
    color: Color,

    slider: Slider,
    tap_btn: DRectButton,
    tap_rect: Rect,
    tap_calibration: Option<TapCalibration>,

    tap_markers: Vec<(f32, f32)>,
}

impl OffsetPage {
    const FADE_TIME: f32 = 0.8;
    const TAP_FADE_IN_TIME: f32 = 0.12;
    const TAP_SPREAD_TIME: f32 = 0.24;

    pub async fn new() -> Result<Self> {
        let mut audio = create_audio_manger(&get_data().config)?;
        let cali = audio.create_music(
            AudioClip::new(load_file("cali.ogg").await?)?,
            MusicParams {
                amplifier: get_data().config.volume_music,
                loop_mix_time: 0.,
                ..Default::default()
            },
        )?;
        let cali_hit = audio.create_sfx(AudioClip::new(load_file("cali_hit.ogg").await?)?, None)?;

        let mut tm = TimeManager::new(1., true);
        tm.force = 3e-2;

        let respack = ResourcePack::from_path(get_data().config.res_pack_path.as_ref())
            .await
            .context("Failed to load resource pack")?;
        let click = respack.note_style.click.clone();
        let emitter = ParticleEmitter::new(&respack, get_data().config.note_scale, respack.info.hide_particles)?;
        Ok(Self {
            _audio: audio,
            cali,
            cali_hit,

            tm,
            cali_last: false,

            click,
            _hit_fx: respack.hit_fx,
            emitter,
            color: respack.info.fx_perfect(),

            slider: Slider::new(-MAX_OFFSET * 1000.0..MAX_OFFSET * 1000.0, 5.),
            tap_btn: DRectButton::new().no_sound(),
            tap_rect: Rect::default(),
            tap_calibration: None,

            tap_markers: Vec::new(),
        })
    }
}

impl Page for OffsetPage {
    fn can_play_bgm(&self) -> bool {
        false
    }

    fn label(&self) -> Cow<'static, str> {
        tl!("label")
    }

    fn exit(&mut self) -> Result<()> {
        save_data()?;
        Ok(())
    }

    fn enter(&mut self, _s: &mut SharedState) -> Result<()> {
        self.tap_calibration = None;
        self.tap_markers.clear();
        self.cali.seek_to(0.)?;
        self.cali.play()?;
        self.tm.reset();
        Ok(())
    }

    fn pause(&mut self) -> Result<()> {
        self.tap_calibration = None;
        save_data()?;
        self.tm.pause();
        self.cali.pause()?;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.tm.resume();
        self.cali.play()?;
        Ok(())
    }

    fn touch(&mut self, touch: &Touch, s: &mut SharedState) -> Result<bool> {
        let t = s.t;
        let config = &mut get_data_mut().config;
        let mut offset = config.offset * 1000.;
        if let Some(changed) = self.slider.touch(touch, t, &mut offset) {
            if changed {
                self.tap_calibration = None;
                config.offset = offset / 1000.;
            }
            return Ok(true);
        }
        if self.tap_btn.touch(touch, t) {
            self.tap_markers.clear();
            self.tap_calibration = if self.tap_calibration.is_some() {
                None
            } else {
                Some(TapCalibration::default())
            };
            return Ok(true);
        }
        if touch.phase == TouchPhase::Started && self.tap_rect.contains(touch.position) {
            let delay = if touch.time.is_finite() {
                (get_uptime() - touch.time).max(0.)
            } else {
                0.
            };
            let music_time = self.tm.now() - delay;
            let visual_offset = if self.tap_calibration.is_some() { 0. } else { config.offset as f64 };
            let phase = (music_time - visual_offset).rem_euclid(CALIBRATION_PERIOD) - CALIBRATION_BEAT;
            if self.tap_calibration.is_some() {
                self.tap_markers.clear();
            }
            self.tap_markers.push((t, phase as f32));
            if let Some(calibration) = &mut self.tap_calibration {
                if let Some(offset) = calibration.record(music_time, self.tm.real_time() - delay) {
                    // Use whole milliseconds, matching the displayed value.
                    let offset_ms = (offset * 1000.).round() as i32;
                    config.offset = offset_ms as f32 / 1000.;
                    self.tap_calibration = None;
                    save_data()?;
                    show_message(tl!("tap-done", "offset" => offset_ms)).ok();
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn update(&mut self, _s: &mut SharedState) -> Result<()> {
        if !self.cali.paused() {
            let pos = self.cali.position();
            let now = self.tm.now();
            if now > CALIBRATION_PERIOD {
                self.tm.seek_to(now - CALIBRATION_PERIOD);
                self.tm.dont_wait();
            }
            let now = self.tm.now();
            if now - pos >= -1. {
                self.tm.update(pos);
            }
        }
        Ok(())
    }

    fn render(&mut self, ui: &mut Ui, s: &mut SharedState) -> Result<()> {
        let t = s.t;
        s.render_fader(ui, |ui| {
            let lf = -0.92;
            let mut r = ui.content_rect();
            r.w += r.x - lf;
            r.x = lf;
            ui.fill_path(&r.rounded(0.02), semi_black(0.4));
            self.tap_rect = ui.rect_to_global(Rect::new(r.x, r.y, -r.x, r.h));

            let ct = (-0.4, r.bottom() - 0.12);
            let hw = 0.4;
            let hh = 0.005;
            ui.fill_rect(Rect::new(ct.0 - hw, ct.1 - hh, hw * 2., hh * 2.), WHITE);

            let ot = t;

            let config = &get_data().config;
            let visual_offset = if self.tap_calibration.is_some() { 0. } else { config.offset as f64 };
            let phase = (self.tm.now() - visual_offset).rem_euclid(CALIBRATION_PERIOD) - CALIBRATION_BEAT;
            let ny = ct.1 + phase as f32 * 0.6;
            if phase <= 0. {
                let w = NOTE_WIDTH_RATIO_BASE as f32 * config.note_scale * 2.;
                let h = w * self.click.height() / self.click.width();
                let r = Rect::new(ct.0 - w / 2., ny, w, h);
                ui.fill_rect(r, (*self.click, r, ScaleType::Fit));
                self.cali_last = true;
            } else {
                if self.cali_last {
                    let g = ui.to_global(ct);
                    self.emitter.emit_at(vec2(g.0, g.1), 0., self.color);
                    // During tap calibration the unshifted music is the timing reference.
                    if self.tap_calibration.is_none() {
                        let _ = self.cali_hit.play(PlaySfxParams {
                            amplifier: config.volume_sfx,
                        });
                    }
                }
                self.cali_last = false;
            }

            self.tap_markers.retain(|(time, _)| ot - time < Self::FADE_TIME);
            let reduced_motion = get_data().prefer_reduced_motion;
            for &(time, phase) in &self.tap_markers {
                let elapsed = (ot - time).max(0.);
                let fade_in = (elapsed / Self::TAP_FADE_IN_TIME).min(1.);
                let fade_out = ((Self::FADE_TIME - elapsed) / (Self::FADE_TIME / 2.)).min(1.);
                let spread = (elapsed / Self::TAP_SPREAD_TIME).min(1.);
                let half_width = if reduced_motion { hw } else { hw * (1. - (1. - spread).powi(3)) };
                let c = Color {
                    a: fade_in * fade_out * self.color.a,
                    ..self.color
                };
                let pos = ct.1 + phase * 0.6;
                ui.fill_rect(Rect::new(ct.0 - half_width, pos - hh, half_width * 2., hh * 2.), c);
            }

            let offset = config.offset * 1000.;
            let center_y = r.center().y;
            self.slider
                .render(ui, Rect::new(0.46, center_y - 0.1, 0.45, 0.2), ot, offset, format!("{offset:.0}ms"));
            let (hint, button_text) = match &self.tap_calibration {
                Some(calibration) => {
                    (tl!("tap-instruction"), Cow::Owned(tl!("tap-cancel", "count" => calibration.samples.len(), "total" => TAP_COUNT)))
                }
                None => (tl!("tap-hint"), tl!("tap-start")),
            };
            ui.text(hint)
                .pos(0.46, center_y - 0.13)
                .anchor(0.5, 0.5)
                .size(0.5)
                .max_width(0.82)
                .multiline()
                .draw();
            self.tap_btn
                .render_text(ui, Rect::new(0.12, center_y + 0.09, 0.68, 0.1), ot, button_text, 0.55, self.tap_calibration.is_none());
        });

        self.emitter.draw(get_frame_time());

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_calibration_uses_median_signed_offset() {
        let mut calibration = TapCalibration::default();
        for (beat, offset) in [-0.10, -0.12, -0.08, 0.35, -0.11].into_iter().enumerate() {
            let beat_time = (beat as f64) * CALIBRATION_PERIOD + CALIBRATION_BEAT;
            let result = calibration.record(beat_time + offset, beat_time + offset);
            if beat == TAP_COUNT - 1 {
                assert!((result.unwrap() + 0.10).abs() < 1e-6);
            } else {
                assert!(result.is_none());
            }
        }
    }

    #[test]
    fn tap_calibration_ignores_duplicate_and_off_beat_taps() {
        let mut calibration = TapCalibration::default();
        assert!(calibration.record(0.2, 0.2).is_none());
        assert!(calibration.samples.is_empty());

        // The music time wraps every two seconds while real time increases.
        for beat in 0..TAP_COUNT {
            let real_time = beat as f64 * CALIBRATION_PERIOD + 1.2;
            let result = calibration.record(1.2, real_time);
            if beat == TAP_COUNT - 1 {
                assert!((result.unwrap() - 0.2).abs() < 1e-6);
            } else {
                assert!(result.is_none());
                assert!(calibration.record(1.3, real_time + 0.1).is_none());
                assert_eq!(calibration.samples.len(), beat + 1);
            }
        }
    }
}
