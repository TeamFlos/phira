use anyhow::{bail, ensure, Context, Result};
use prpr::config::{Config, Mods};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

pub const USAGE: &str = "phira-main --benchmark <chart.zip|directory> [options]
phira-main --benchmark-config <scenario.json>
  PHIRA_RENDER_BACKEND=opengl|vulkan (default: Vulkan on Windows/Linux, OpenGL elsewhere)
  --start <seconds>       Play from the beginning, start warmup at this chart time (alias --warmup)
  --discard <seconds>     Discard this many seconds after --start before sampling (default: 0)
  --duration <seconds>    Measurement duration after warmup/discard (default: until track end)
  --resolution <WxH>      Default: 1280x720
  --msaa <1|2|4|8>        Chart samples (default: 1)
  --particle <true|false> Default: true
  --effects <true|false>  Default: true
  --fxaa <true|false>     Default: false
  --vsync <true|false>    Request swap interval 1 or 0 (default: false)
  --min-frames <count>    Fail if fewer frames are sampled (default: 0)
  --runs <count>          Measure independent processes and aggregate (default: 1)
  --output <directory>    Default: benchmark-results

With --runs > 1, each run writes run-XX/{frames.csv,metadata.json,summary.json}; the root gets aggregate.json.";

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
    pub discard: f64,
    pub duration: Option<f64>,
    pub min_frames: u64,
    pub runs: u32,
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
            discard: 0.,
            duration: None,
            min_frames: 0,
            runs: 1,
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
                    "--discard" => s.discard = value.parse()?,
                    "--duration" => s.duration = Some(value.parse()?),
                    "--min-frames" => s.min_frames = value.parse()?,
                    "--runs" => s.runs = value.parse()?,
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
        ensure!(scenario.discard.is_finite() && scenario.discard >= 0., "invalid discard time");
        ensure!((scenario.start + scenario.discard).is_finite(), "invalid warmup interval");
        if let Some(duration) = scenario.duration {
            ensure!(duration.is_finite() && duration > 0., "invalid duration");
        }
        ensure!((1..=100).contains(&scenario.runs), "runs must be between 1 and 100");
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn args(items: &[&str]) -> std::vec::IntoIter<String> {
        items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>().into_iter()
    }

    #[test]
    fn parses_cli_options() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let chart = dir.path().join("chart.zip");
        let output = dir.path().join("out");
        let scenario = Scenario::parse(args(&[
            "--benchmark",
            chart.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--resolution",
            "640x360",
            "--start",
            "1.5",
            "--discard",
            "0.5",
            "--duration",
            "2.5",
            "--min-frames",
            "100",
            "--runs",
            "3",
            "--msaa",
            "4",
            "--particle",
            "false",
            "--effects",
            "false",
            "--fxaa",
            "false",
            "--vsync",
            "true",
        ]))?;
        assert_eq!(scenario.chart, chart);
        assert_eq!(scenario.output, output);
        assert_eq!(scenario.resolution, [640, 360]);
        assert_eq!(scenario.start, 1.5);
        assert_eq!(scenario.discard, 0.5);
        assert_eq!(scenario.duration, Some(2.5));
        assert_eq!(scenario.min_frames, 100);
        assert_eq!(scenario.runs, 3);
        assert!(scenario.vsync);
        assert_eq!(scenario.render.sample_count, 4);
        assert!(!scenario.render.particle);
        assert!(scenario.render.disable_effect);
        assert!(!scenario.render.fxaa);
        Ok(())
    }

    #[test]
    fn parses_json_config_relative_to_its_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("scenario.json");
        fs::write(
            &config,
            r#"{
                "chart": "charts/song",
                "output": "out",
                "resolution": [800, 450],
                "vsync": false,
                "render": {"sample_count": 2, "particle": false, "disable_effect": false, "fxaa": true},
                "warmup": 2.0,
                "discard": 0.25,
                "duration": 1.0,
                "min_frames": 50,
                "runs": 2
            }"#,
        )?;
        let scenario = Scenario::parse(args(&["--benchmark-config", config.to_str().unwrap()]))?;
        assert_eq!(scenario.version, 1);
        assert_eq!(scenario.mode, "realtime");
        assert_eq!(scenario.chart, dir.path().join("charts/song"));
        assert_eq!(scenario.output, dir.path().join("out"));
        assert_eq!(scenario.resolution, [800, 450]);
        assert_eq!(scenario.start, 2.0);
        assert_eq!(scenario.discard, 0.25);
        assert_eq!(scenario.duration, Some(1.0));
        assert_eq!(scenario.min_frames, 50);
        assert_eq!(scenario.runs, 2);
        assert_eq!(scenario.render.sample_count, 2);
        assert!(scenario.render.fxaa);
        Ok(())
    }

    #[test]
    fn rejects_invalid_configurations() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let chart = dir.path().join("chart");
        let output = dir.path().join("out");
        let base = ["--benchmark", chart.to_str().unwrap(), "--output", output.to_str().unwrap()];
        let err = |extra: &[&str]| -> String {
            let mut items = base.to_vec();
            items.extend_from_slice(extra);
            Scenario::parse(args(&items)).map(|_| ()).unwrap_err().to_string()
        };
        assert!(err(&["--msaa", "3"]).contains("expected 1, 2, 4 or 8 samples"));
        assert!(err(&["--effects", "false", "--fxaa", "true"]).contains("FXAA requires effects"));
        assert!(err(&["--start", "-1"]).contains("invalid start time"));
        assert!(err(&["--discard", "-1"]).contains("invalid discard time"));
        assert!(err(&["--duration", "0"]).contains("invalid duration"));
        assert!(err(&["--runs", "0"]).contains("runs must be between 1 and 100"));
        assert!(err(&["--runs", "101"]).contains("runs must be between 1 and 100"));
        assert!(err(&["--resolution", "0x720"]).contains("invalid resolution"));
        assert!(err(&["--bogus", "1"]).contains("unknown option"));
        assert!(err(&["--start"]).contains("missing value"));

        let wrong_version = dir.path().join("wrong.json");
        fs::write(&wrong_version, r#"{"version": 2, "chart": "c.json", "output": "o"}"#)?;
        let err = Scenario::parse(args(&["--benchmark-config", wrong_version.to_str().unwrap()]))
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("expected version 1, mode realtime"));

        let invalid_json = dir.path().join("invalid.json");
        fs::write(&invalid_json, r#"{"unknown_field": true}"#)?;
        let err = Scenario::parse(args(&["--benchmark-config", invalid_json.to_str().unwrap()]))
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid benchmark config"));
        Ok(())
    }

    #[test]
    fn game_config_fixes_autoplay_workload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let chart = dir.path().join("chart");
        let output = dir.path().join("out");
        let scenario = Scenario::parse(args(&[
            "--benchmark",
            chart.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--msaa",
            "2",
            "--particle",
            "false",
            "--effects",
            "false",
            "--fxaa",
            "false",
        ]))?;
        let config = scenario.game_config();
        assert!(config.mods.contains(Mods::AUTOPLAY));
        assert!(!config.interactive);
        assert!(config.offline_mode);
        assert_eq!(config.sample_count, 2);
        assert!(!config.particle);
        assert!(config.disable_effect);
        assert!(!config.fxaa);
        Ok(())
    }
}
