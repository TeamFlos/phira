//! One realtime autoplay capture per process. The caller schedules runs and analyzes frames.
mod report;
mod scenario;

use anyhow::{ensure, Context, Result};
use macroquad::prelude::{get_internal_gl, next_frame, screen_height, screen_width};
use miniquad::{conf::RenderingBackend, gl, Backend};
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
use std::{cell::Cell, ffi::CStr, rc::Rc, time::Instant};

// Not exported by miniquad's desktop GL bindings.
const GL_VENDOR: u32 = 0x1F00;
const GL_RENDERER: u32 = 0x1F01;
const GL_MAX_SAMPLES: u32 = 0x8D57;
const GL_SAMPLE_BUFFERS: u32 = 0x80A8;
const GL_SAMPLES: u32 = 0x80A9;

fn gl_window_sample_count() -> Result<u32> {
    // Query before any chart render target is bound. GL reports zero for single sampling.
    let (mut framebuffer, mut buffers, mut samples) = (0, 0, 0);
    unsafe {
        gl::glGetIntegerv(gl::GL_FRAMEBUFFER_BINDING, &mut framebuffer);
        ensure!(framebuffer == 0, "expected the default OpenGL framebuffer");
        gl::glGetIntegerv(GL_SAMPLE_BUFFERS, &mut buffers);
        gl::glGetIntegerv(GL_SAMPLES, &mut samples);
    }
    Ok(if buffers == 0 { 1 } else { samples as u32 })
}

fn gl_string(name: u32) -> Option<String> {
    // Called on the render thread with the GL context current.
    unsafe {
        let ptr = gl::glGetString(name);
        (!ptr.is_null()).then(|| CStr::from_ptr(ptr.cast()).to_string_lossy().into_owned())
    }
}

pub fn run() -> Result<()> {
    if std::env::args().nth(2).as_deref() == Some("--help") {
        println!("{}", scenario::USAGE);
        return Ok(());
    }
    let scenario = Scenario::parse(std::env::args().skip(1))?;
    if scenario.output.try_exists()? {
        ensure!(scenario.output.read_dir()?.next().is_none(), "benchmark output directory must be empty");
    }
    let mut conf = prpr::build_conf();
    let requested = match conf.platform.rendering_backend {
        RenderingBackend::OpenGl => "opengl",
        RenderingBackend::Vulkan => "vulkan",
    };
    if let Ok(value) = std::env::var("PHIRA_RENDER_BACKEND") {
        ensure!(value.eq_ignore_ascii_case(requested), "unsupported PHIRA_RENDER_BACKEND: {value}");
    }
    [conf.window_width, conf.window_height] = scenario.resolution;
    conf.window_resizable = false;
    conf.platform.swap_interval = Some(i32::from(scenario.vsync));

    // The window can close before the future returns. Never treat that as a completed run.
    let result = Rc::new(Cell::new(None));
    let completion = result.clone();
    macroquad::Window::from_config(conf, async move {
        completion.set(Some(play(scenario, requested).await));
    });
    cleanup_audio();
    result.take().context("benchmark window closed before completion")?
}

fn backend_metadata(requested: &str, samples: u32) -> Result<(serde_json::Value, u32)> {
    // Inspect the context created for this window, not a separately enumerated GPU.
    let context = unsafe { get_internal_gl() }.quad_context;
    let info = context.info();
    match info.backend {
        Backend::OpenGl => {
            ensure!(requested == "opengl", "requested {requested}, got OpenGL");
            let mut max_samples = 0;
            unsafe { gl::glGetIntegerv(GL_MAX_SAMPLES, &mut max_samples) };
            if samples > 1 {
                ensure!(info.features.resolve_attachments, "OpenGL context does not support MSAA resolve");
                ensure!(samples as i32 <= max_samples, "MSAA exceeds GL_MAX_SAMPLES ({max_samples})");
            }
            let backend = json!({
                "api": "opengl",
                "api_version": info.gl_version_string,
                "renderer": gl_string(GL_RENDERER),
                "vendor": gl_string(GL_VENDOR),
                "max_samples": (max_samples > 0).then_some(max_samples),
                "resolve_attachments": info.features.resolve_attachments,
            });
            Ok((backend, gl_window_sample_count()?))
        }
        #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
        Backend::Vulkan => {
            use ash::vk;
            use miniquad::graphics::vulkan::{vk_sample_count_flags, vk_texture_format};

            ensure!(requested == "vulkan", "requested {requested}, got Vulkan");
            let vk = context.vulkan_context().context("missing Vulkan context")?;
            let device = unsafe { vk.instance.get_physical_device_properties(vk.physical_device) };
            if samples > 1 {
                // Match miniquad's chart attachment selection; it silently rounds down.
                let format = vk_texture_format(miniquad::TextureParams::default().format, miniquad::TextureAccess::RenderTarget);
                let image = unsafe {
                    vk.instance.get_physical_device_image_format_properties(
                        vk.physical_device,
                        format,
                        vk::ImageType::TYPE_2D,
                        vk::ImageTiling::OPTIMAL,
                        vk::ImageUsageFlags::COLOR_ATTACHMENT,
                        vk::ImageCreateFlags::empty(),
                    )
                }?;
                let supported = image.sample_counts & device.limits.framebuffer_color_sample_counts & device.limits.framebuffer_depth_sample_counts;
                let actual = vk_sample_count_flags(samples, supported).as_raw();
                ensure!(actual == samples, "requested {samples}x MSAA, Vulkan would use {actual}x");
            }
            let queue_families = unsafe { vk.instance.get_physical_device_queue_family_properties(vk.physical_device) };
            let timestamp_valid_bits = queue_families
                .get(vk.queue_family_index as usize)
                .map(|family| family.timestamp_valid_bits);
            let version = device.api_version;
            let renderer = unsafe { CStr::from_ptr(device.device_name.as_ptr()) }.to_string_lossy();
            let backend = json!({
                "api": "vulkan",
                "api_version": format!("{}.{}.{}", vk::api_version_major(version), vk::api_version_minor(version), vk::api_version_patch(version)),
                "renderer": renderer,
                "present_mode": format!("{:?}", vk.present_mode()),
                "driver_version": device.driver_version,
                "vendor_id": device.vendor_id,
                "device_id": device.device_id,
                "device_type": format!("{:?}", device.device_type),
                "timestamp_period_ns": device.limits.timestamp_period,
                "timestamp_valid_bits": timestamp_valid_bits,
            });
            Ok((backend, vk.default_sample_count()))
        }
        actual => anyhow::bail!("requested {requested}, got {actual:?}"),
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

async fn play(scenario: Scenario, requested: &str) -> Result<()> {
    let runtime = super::init_runtime()?;
    let _guard = runtime.enter();
    macroquad::window::set_pause_resume_listener(report::record_window_event);
    let (backend, window_sample_count) = backend_metadata(requested, scenario.render.sample_count)?;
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
    let chart_lines = game.chart.lines.len();
    let chart_notes: usize = game.chart.lines.iter().map(|line| line.notes.len()).sum();
    let chart_effects = game.chart.extra.effects.len() + game.chart.extra.global_effects.len();
    let metadata = json!({
        "schema_version": 1,
        "game": {
            "version": env!("VERSION_STRING"),
        },
        "chart": {
            "path": scenario.chart,
            "sha256": hex::encode(Sha256::digest(game.chart_bytes())),
            "lines": chart_lines,
            "notes": chart_notes,
            "effects": chart_effects,
        },
        "benchmark": {
            "mode": "realtime",
            "start_s": scenario.start,
            "duration_s": end - scenario.start,
        },
        "render": {
            "resolution": scenario.resolution,
            "window_mode": "windowed",
            "window_sample_count": window_sample_count,
            "vsync_requested": scenario.vsync,
            "config": scenario.render,
            "post_processing_enabled": !game.res.no_effect,
        },
        "backend": backend,
    });
    let mut main = Main::new(Box::new(game), TimeManager::default(), None).await?;
    let mut samples = Vec::with_capacity(((end - scenario.start) * 1000.).ceil() as usize);
    let mut frame_start = Instant::now();
    loop {
        ensure!(!main.paused(), "playback paused unexpectedly");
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
        // Label the complete frame by its update time. The intro is clamped to zero.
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
    report::write(&scenario.output, metadata, &samples)
}
