//! One local autoplay run per process. Comparisons and repetitions belong to the caller.
mod report;
mod scenario;

use anyhow::{ensure, Context, Result};
use macroquad::prelude::{get_internal_gl, next_frame, screen_height, screen_width};
use miniquad::gl;
use prpr::{
    fs::{fs_from_file, load_info},
    scene::{GameMode, GameScene, LoadingScene},
    time::TimeManager,
    ui::cleanup_audio,
    Main,
};
use report::Sample;
use scenario::Scenario;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{cell::Cell, ffi::CStr, rc::Rc, sync::mpsc, time::Instant};

// Not exported by miniquad's desktop GL bindings.
const GL_RENDERER: u32 = 0x1F01;
const GL_MAX_SAMPLES: u32 = 0x8D57;

pub fn run() -> Result<()> {
    if std::env::args().nth(2).as_deref() == Some("--help") {
        println!("{}", scenario::USAGE);
        return Ok(());
    }
    let scenario = Scenario::parse(std::env::args().skip(1))?;
    if scenario.output.try_exists()? {
        ensure!(scenario.output.read_dir()?.next().is_none(), "benchmark output directory must be empty");
    }
    if let Ok(backend) = std::env::var("PHIRA_RENDER_BACKEND") {
        ensure!(backend.eq_ignore_ascii_case("opengl"), "this build only supports OpenGL, requested {backend}");
    }
    let mut conf = prpr::build_conf();
    [conf.window_width, conf.window_height] = scenario.resolution;
    conf.window_resizable = false;
    conf.platform.swap_interval = Some(i32::from(scenario.vsync));

    // The window can close before the future returns. Never treat that as a completed run.
    let result = Rc::new(Cell::new(None));
    let completion = result.clone();
    macroquad::Window::from_config(conf, async move {
        completion.set(Some(play(scenario).await));
    });
    cleanup_audio();
    result.take().context("benchmark window closed before completion")?
}

fn gl_string(name: u32) -> Option<String> {
    // Called on the render thread with the GL context current.
    unsafe {
        let ptr = gl::glGetString(name);
        (!ptr.is_null()).then(|| CStr::from_ptr(ptr.cast()).to_string_lossy().into_owned())
    }
}

async fn load_game(scenario: &Scenario, clock: Rc<Cell<f64>>) -> Result<GameScene> {
    let mut fs = fs_from_file(&scenario.chart).with_context(|| format!("open {}", scenario.chart.display()))?;
    let info = load_info(fs.as_mut()).await?;
    // LoadingScene normally substitutes a black texture on failure, changing the workload.
    let (illustration, background, _) = LoadingScene::load(fs.as_mut(), &info.illustration)
        .await
        .context("load chart illustration")?;
    GameScene::new(
        GameMode::Normal,
        info,
        scenario.game_config(),
        fs,
        None,
        background,
        illustration,
        None,
        Some(Box::new(move |t, _, _| clock.set(t))),
        None,
    )
    .await
}

async fn play(scenario: Scenario) -> Result<()> {
    let runtime = super::init_runtime()?;
    let _guard = runtime.enter();
    let (tx, rx) = mpsc::channel();
    *super::MESSAGES_TX.lock().unwrap() = Some(tx);
    unsafe { get_internal_gl() }
        .quad_context
        .display_mut()
        .set_pause_resume_listener(super::on_pause_resume);
    let (_, mut painter) = super::load_fonts().await.context("load assets/phigros.ttf and assets/font.ttf")?;
    let time = Rc::new(Cell::new(0.));
    // Tokio's file reads wake their caller; macroquad's frame waker panics on wake.
    // Poll on the render thread with the same adapter as LoadingScene.
    let mut loading = std::pin::pin!(load_game(&scenario, time.clone()));
    let game = loop {
        if let Some(result) = prpr::ext::poll_future(loading.as_mut()) {
            break result?;
        }
        next_frame().await;
    };
    let available = game.chart_end_time();
    let end = scenario.duration.map_or(available, |d| scenario.start + d);
    ensure!(scenario.start < end && end <= available, "requested interval does not fit chart (ends at {available}s)");
    if scenario.render.sample_count > 1 {
        let mut max_samples = 0;
        unsafe { gl::glGetIntegerv(GL_MAX_SAMPLES, &mut max_samples) };
        ensure!(scenario.render.sample_count as i32 <= max_samples, "MSAA exceeds GL_MAX_SAMPLES ({max_samples})");
    }
    let metadata = json!({
        "schema_version": 1,
        "game": {
            "version": env!("VERSION_STRING"),
            "video_build": cfg!(feature = "video"),
        },
        "chart": {
            "path": scenario.chart,
            "sha256": hex::encode(Sha256::digest(game.chart_bytes())),
        },
        "benchmark": {
            "mode": "realtime",
            "start_s": scenario.start,
            "duration_s": end - scenario.start,
        },
        "render": {
            "resolution": scenario.resolution,
            "vsync_requested": scenario.vsync,
            "config": scenario.render,
            "post_processing_enabled": !game.res.no_effect,
        },
        "backend": {
            "api": "opengl",
            "api_version": gl_string(gl::GL_VERSION),
            "renderer": gl_string(GL_RENDERER),
        },
    });
    let mut main = Main::new(Box::new(game), TimeManager::default(), None).await?;
    let mut samples = Vec::with_capacity(((end - scenario.start) * 1000.).ceil() as usize);
    let mut frame_start = Instant::now();
    loop {
        ensure!(rx.try_recv().is_err() && !main.paused(), "playback interrupted");
        ensure!([screen_width() as i32, screen_height() as i32] == scenario.resolution, "window size differs from requested resolution");
        let previous = time.get();
        let update_start = Instant::now();
        main.update()?;
        let update_end = Instant::now();
        let t = time.get();
        ensure!(!main.should_exit() && (previous == 0. || t > previous), "chart playback stopped early");
        if t >= end {
            break;
        }
        let render_start = Instant::now();
        main.render(&mut painter)?;
        let render_end = Instant::now();
        prpr::ext::flush_pending_texture_deletions();
        let yield_start = Instant::now();
        next_frame().await;
        let next = Instant::now();
        // GameScene clamps its intro and positive chart offsets to zero.
        if t > 0. && t >= scenario.start {
            samples.push(Sample {
                chart_time_s: t,
                frame_ns: (next - frame_start).as_nanos() as u64,
                update_ns: (update_end - update_start).as_nanos() as u64,
                render_cpu_ns: (render_end - render_start).as_nanos() as u64,
                yield_ns: (next - yield_start).as_nanos() as u64,
            });
        }
        frame_start = next;
    }
    ensure!(!samples.is_empty(), "no frames in measurement interval");
    report::write(&scenario.output, &metadata, &mut samples)
}
