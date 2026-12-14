#![feature(portable_simd)]

pub mod bin;
pub mod config;
pub mod core;
pub mod dir;
pub mod ext;
pub mod fs;
pub mod info;
pub mod judge;
pub mod parse;
pub mod particle;
pub mod scene;
pub mod task;
pub mod time;
pub mod ui;

#[cfg(feature = "log")]
pub mod log;

#[rustfmt::skip]
#[cfg(closed)]
pub mod inner;

pub use scene::Main;

pub fn build_conf() -> macroquad::window::Conf {
    macroquad::window::Conf {
        window_title: "Phira".to_string(),
        window_width: 973,
        window_height: 608,
        platform: miniquad::conf::Platform {
            // The local backend currently supports Vulkan on Windows and Linux.
            // Retain the platform renderer elsewhere, including browser builds.
            rendering_backend: if cfg!(all(any(target_os = "windows", target_os = "linux"), not(target_env = "ohos")))
                && !std::env::var("PHIRA_RENDER_BACKEND").is_ok_and(|value| value.eq_ignore_ascii_case("opengl"))
            {
                miniquad::conf::RenderingBackend::Vulkan
            } else {
                miniquad::conf::RenderingBackend::OpenGl
            },
            ..Default::default()
        },
        ..Default::default()
    }
}
