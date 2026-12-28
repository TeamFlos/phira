use anyhow::{bail, ensure, Context, Result};
use prpr::config::{Config, Mods};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

pub const USAGE: &str = "phira-main --benchmark <chart.zip|directory> [options]
phira-main --benchmark-config <scenario.json>
  PHIRA_RENDER_BACKEND=opengl|vulkan (default: Vulkan on Windows/Linux, OpenGL elsewhere)
  --start <seconds>       Play from the beginning, measure from this chart time (alias --warmup)
  --duration <seconds>    Default: until the end of the track
  --resolution <WxH>      Default: 1280x720
  --msaa <1|2|4|8>        Chart samples (default: 1)
  --particle <true|false> Default: true
  --effects <true|false>  Default: true
  --fxaa <true|false>     Default: false
  --vsync <true|false>    Request swap interval 1 or 0 (default: false)
  --output <directory>    Default: benchmark-results";

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Render {
    pub sample_count: u32,
    pub particle: bool,
    pub disable_effect: bool,
    pub fxaa: bool,
}

impl Default for Render {
    fn default() -> Self {
        Self {
            sample_count: 1,
            particle: true,
            disable_effect: false,
            fxaa: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scenario {
    version: u32,
    mode: String,
    pub chart: PathBuf,
    pub output: PathBuf,
    pub resolution: [i32; 2],
    pub vsync: bool,
    pub render: Render,
    #[serde(alias = "warmup")]
    pub start: f64,
    pub duration: Option<f64>,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            version: 1,
            mode: "realtime".into(),
            chart: PathBuf::new(),
            output: "benchmark-results".into(),
            resolution: [1280, 720],
            vsync: false,
            render: Render::default(),
            start: 0.,
            duration: None,
        }
    }
}

impl Scenario {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let flag = args.next().context(USAGE)?;
        let path = PathBuf::from(args.next().context(USAGE)?);
        let mut base = std::env::current_dir()?;
        let mut scenario = if flag == "--benchmark-config" {
            ensure!(args.next().is_none(), "--benchmark-config takes only a JSON file");
            let file = fs::File::open(&path).with_context(|| format!("open {}", path.display()))?;
            base.push(path.parent().context("missing config path")?);
            serde_json::from_reader(file).context("invalid benchmark config")?
        } else {
            let mut s = Self {
                chart: path,
                ..Self::default()
            };
            while let Some(option) = args.next() {
                let value = args.next().with_context(|| format!("missing value for {option}"))?;
                match option.as_str() {
                    "--output" => s.output = value.into(),
                    "--resolution" => {
                        let (w, h) = value.split_once('x').context("expected WIDTHxHEIGHT")?;
                        s.resolution = [w.parse()?, h.parse()?];
                    }
                    "--start" | "--warmup" => s.start = value.parse()?,
                    "--duration" => s.duration = Some(value.parse()?),
                    "--vsync" => s.vsync = value.parse()?,
                    "--msaa" => s.render.sample_count = value.parse()?,
                    "--particle" => s.render.particle = value.parse()?,
                    "--effects" => s.render.disable_effect = !value.parse::<bool>()?,
                    "--fxaa" => s.render.fxaa = value.parse()?,
                    _ => bail!("unknown option: {option}\n{USAGE}"),
                }
            }
            s
        };
        ensure!(scenario.version == 1 && scenario.mode == "realtime", "expected version 1, mode realtime");
        ensure!(!scenario.chart.as_os_str().is_empty() && !scenario.output.as_os_str().is_empty(), "missing chart or output path");
        ensure!(scenario.start.is_finite() && scenario.start >= 0., "invalid start time");
        if let Some(duration) = scenario.duration {
            ensure!(duration.is_finite() && duration > 0., "invalid duration");
        }
        ensure!(scenario.resolution.iter().all(|n| (1..=32767).contains(n)), "invalid resolution");
        ensure!(matches!(scenario.render.sample_count, 1 | 2 | 4 | 8), "expected 1, 2, 4 or 8 samples");
        ensure!(!scenario.render.disable_effect || !scenario.render.fxaa, "FXAA requires effects");
        // init_assets changes the process working directory.
        scenario.chart = base.join(scenario.chart);
        scenario.output = base.join(scenario.output);
        Ok(scenario)
    }

    pub fn game_config(&self) -> Config {
        let mut config = Config::default();
        config.mods.insert(Mods::AUTOPLAY);
        config.interactive = false;
        config.offline_mode = true;
        config.sample_count = self.render.sample_count;
        config.particle = self.render.particle;
        config.disable_effect = self.render.disable_effect;
        config.fxaa = self.render.fxaa;
        config
    }
}
