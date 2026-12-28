//! Realtime autoplay benchmark. Each run uses one process and one window; `--runs` orchestrates repeats.
mod metadata;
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
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    ffi::{CStr, OsString},
    fs,
    io::Write,
    path::PathBuf,
    process::Command,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

// Not exported by miniquad's desktop GL bindings.
const GL_VENDOR: u32 = 0x1F00;
const GL_RENDERER: u32 = 0x1F01;
const GL_MAX_SAMPLES: u32 = 0x8D57;
const CHILD_ENV: &str = "PHIRA_BENCHMARK_CHILD";
const OUTPUT_ENV: &str = "PHIRA_BENCHMARK_OUTPUT";

static WINDOW_PAUSE_EVENTS: AtomicU64 = AtomicU64::new(0);
static WINDOW_RESUME_EVENTS: AtomicU64 = AtomicU64::new(0);

fn record_window_event(paused: bool) {
    let counter = if paused { &WINDOW_PAUSE_EVENTS } else { &WINDOW_RESUME_EVENTS };
    counter.fetch_add(1, Ordering::Relaxed);
}

fn gl_string(name: u32) -> Option<String> {
    // Called on the render thread with the GL context current.
    unsafe {
        let ptr = gl::glGetString(name);
        (!ptr.is_null()).then(|| CStr::from_ptr(ptr.cast()).to_string_lossy().into_owned())
    }
}

fn measurement_interval(start: f64, discard: f64, duration: Option<f64>, available: f64) -> Result<(f64, f64)> {
    let measure_start = start + discard;
    let end = duration.map_or(available, |duration| measure_start + duration);
    ensure!(
        measure_start < end && end <= available,
        "requested interval does not fit chart (warmup {start:.3}s, measure {measure_start:.3}..{end:.3}s, chart ends at {available:.3}s)"
    );
    Ok((measure_start, end))
}

pub fn run() -> Result<()> {
    if std::env::args().nth(2).as_deref() == Some("--help") {
        println!("{}", scenario::USAGE);
        return Ok(());
    }
    let mut scenario = Scenario::parse(std::env::args().skip(1))?;
    if std::env::var_os(CHILD_ENV).is_some() {
        scenario.runs = 1;
        if let Some(output) = std::env::var_os(OUTPUT_ENV) {
            scenario.output = PathBuf::from(output);
        }
    }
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
    if scenario.runs > 1 {
        return run_repeated(&scenario);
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

fn run_repeated(scenario: &Scenario) -> Result<()> {
    let root = &scenario.output;
    if root.try_exists()? {
        ensure!(root.read_dir()?.next().is_none(), "benchmark output directory must be empty");
    }
    fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
    let executable = std::env::current_exe().context("resolve current benchmark executable")?;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut summaries = Vec::with_capacity(scenario.runs as usize);
    let mut metadata = Vec::with_capacity(scenario.runs as usize);
    for index in 1..=scenario.runs {
        let directory = root.join(format!("run-{index:02}"));
        eprintln!("benchmark run {index}/{} -> {}", scenario.runs, directory.display());
        let status = Command::new(&executable)
            .args(&args)
            .env(CHILD_ENV, "1")
            .env(OUTPUT_ENV, &directory)
            .status()
            .with_context(|| format!("spawn benchmark run {index}"))?;
        ensure!(status.success(), "benchmark run {index} failed ({status})");
        let summary_path = directory.join("summary.json");
        let metadata_path = directory.join("metadata.json");
        let summary: Value = serde_json::from_slice(&fs::read(&summary_path).with_context(|| format!("read {}", summary_path.display()))?)
            .with_context(|| format!("parse {}", summary_path.display()))?;
        let run_metadata: Value = serde_json::from_slice(&fs::read(&metadata_path).with_context(|| format!("read {}", metadata_path.display()))?)
            .with_context(|| format!("parse {}", metadata_path.display()))?;
        summaries.push(summary);
        metadata.push(run_metadata);
    }
    let aggregate = report::aggregate_runs(&summaries, &metadata)?;
    let aggregate_path = root.join("aggregate.json");
    let mut file = fs::File::create_new(&aggregate_path).with_context(|| format!("create {}", aggregate_path.display()))?;
    file.write_all(&serde_json::to_vec_pretty(&aggregate)?)?;
    println!("{}", serde_json::to_string_pretty(&aggregate)?);
    Ok(())
}

fn backend_metadata(requested: &str, samples: u32) -> Result<serde_json::Value> {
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
            Ok(json!({
                "api": "opengl",
                "api_version": info.gl_version_string,
                "renderer": gl_string(GL_RENDERER),
                "vendor": gl_string(GL_VENDOR),
                "max_samples": (max_samples > 0).then_some(max_samples),
                "resolve_attachments": info.features.resolve_attachments,
            }))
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
            Ok(json!({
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
            }))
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
    // Record window pause/resume notifications without aborting: miniquad maps
    // window focus changes to these events even though they do not pause Main.
    macroquad::window::set_pause_resume_listener(record_window_event);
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
    let (measure_start, end) = measurement_interval(scenario.start, scenario.discard, scenario.duration, available)?;
    let backend = backend_metadata(requested, scenario.render.sample_count)?;
    let chart_lines = game.chart.lines.len();
    let chart_notes: usize = game.chart.lines.iter().map(|line| line.notes.len()).sum();
    let chart_effects = game.chart.extra.effects.len() + game.chart.extra.global_effects.len();
    let mut metadata = json!({
        "schema_version": report::SCHEMA_VERSION,
        "game": {
            "version": env!("VERSION_STRING"),
            "video_build": cfg!(feature = "video"),
        },
        "build": metadata::build_info(),
        "host": metadata::host_info(),
        "env": metadata::env_info(),
        "chart": {
            "path": scenario.chart,
            "sha256": hex::encode(Sha256::digest(game.chart_bytes())),
            "lines": chart_lines,
            "notes": chart_notes,
            "effects": chart_effects,
        },
        "benchmark": {
            "mode": "realtime",
            "warmup_start_s": scenario.start,
            "start_s": measure_start,
            "discard_s": scenario.discard,
            "duration_s": end - measure_start,
            "min_frames": scenario.min_frames,
        },
        "render": {
            "resolution": scenario.resolution,
            "window_mode": "windowed",
            "vsync_requested": scenario.vsync,
            "config": scenario.render,
            "post_processing_enabled": !game.res.no_effect,
        },
        "backend": backend,
    });
    let pause_before = WINDOW_PAUSE_EVENTS.load(Ordering::Relaxed);
    let resume_before = WINDOW_RESUME_EVENTS.load(Ordering::Relaxed);
    let mut main = Main::new(Box::new(game), TimeManager::default(), None).await?;
    let mut samples = Vec::with_capacity(((end - measure_start) * 1000.).ceil() as usize);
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
        // Require the whole frame interval to lie inside the measurement window.
        if t > 0. && previous >= measure_start {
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
    ensure!(samples.len() as u64 >= scenario.min_frames, "only {} frames measured; {} required by --min-frames", samples.len(), scenario.min_frames);
    let chart_start = samples.first().map(|sample| sample.chart_time_s);
    let chart_end = samples.last().map(|sample| sample.chart_time_s);
    metadata["benchmark"]["measured_frames"] = json!(samples.len());
    metadata["benchmark"]["measured_start_s"] = json!(chart_start);
    metadata["benchmark"]["measured_end_s"] = json!(chart_end);
    metadata["benchmark"]["measured_duration_s"] = json!(chart_start.zip(chart_end).map(|(start, end)| end - start));
    metadata["benchmark"]["window_pause_events"] = json!(WINDOW_PAUSE_EVENTS.load(Ordering::Relaxed).saturating_sub(pause_before));
    metadata["benchmark"]["window_resume_events"] = json!(WINDOW_RESUME_EVENTS.load(Ordering::Relaxed).saturating_sub(resume_before));
    report::write(&scenario.output, &metadata, &mut samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_measurement_interval_after_discard() {
        let (start, end) = measurement_interval(1.0, 2.0, Some(5.0), 20.0).unwrap();
        assert_eq!(start, 3.0);
        assert_eq!(end, 8.0);
        let (start, end) = measurement_interval(1.0, 0.0, None, 20.0).unwrap();
        assert_eq!(start, 1.0);
        assert_eq!(end, 20.0);
        assert!(measurement_interval(1.0, 0.0, Some(30.0), 20.0).is_err());
        assert!(measurement_interval(20.0, 1.0, Some(1.0), 20.0).is_err());
    }
}
