use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub struct Sample {
    pub chart_time_s: f64,
    pub frame_ns: u64,
    pub update_ns: u64,
    pub render_cpu_ns: u64,
    pub yield_ns: u64,
}

// One window per process. Focus changes need not stop the game clock.
static PAUSES: AtomicU64 = AtomicU64::new(0);
static RESUMES: AtomicU64 = AtomicU64::new(0);

pub fn record_window_event(paused: bool) {
    let counter = if paused { &PAUSES } else { &RESUMES };
    counter.fetch_add(1, Ordering::Relaxed);
}

pub fn write(output: &Path, mut metadata: Value, samples: &[Sample]) -> Result<()> {
    metadata["build"] = json!({
        "profile": env!("BUILD_PROFILE"),
        "debug_assertions": cfg!(debug_assertions),
        "rustc": env!("BUILD_RUSTC"),
        "target": env!("BUILD_TARGET"),
        "dirty": env!("BUILD_DIRTY") == "true",
        "features": env!("BUILD_FEATURES").split(',').collect::<Vec<_>>(),
    });
    metadata["benchmark"]["measured_frames"] = json!(samples.len());
    metadata["benchmark"]["window_pause_events"] = json!(PAUSES.load(Ordering::Relaxed));
    metadata["benchmark"]["window_resume_events"] = json!(RESUMES.load(Ordering::Relaxed));

    fs::create_dir_all(output)?;
    let mut csv = BufWriter::new(File::create_new(output.join("frames.csv")).context("create frames.csv (use a fresh output directory)")?);
    writeln!(csv, "frame,chart_time_s,frame_ns,update_ns,render_cpu_ns,yield_ns")?;
    for (index, s) in samples.iter().enumerate() {
        writeln!(csv, "{index},{},{},{},{},{}", s.chart_time_s, s.frame_ns, s.update_ns, s.render_cpu_ns, s.yield_ns)?;
    }
    csv.flush()?;

    // Publish metadata last: a partial CSV is not a completed capture.
    let mut file = tempfile::NamedTempFile::new_in(output)?;
    file.write_all(&serde_json::to_vec_pretty(&metadata)?)?;
    file.persist_noclobber(output.join("metadata.json"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_in_capture_order_and_refuses_to_overwrite() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let samples = [16_666_667, 8_333_333].map(|frame_ns| Sample {
            chart_time_s: 1.5,
            frame_ns,
            update_ns: 100,
            render_cpu_ns: 200,
            yield_ns: 300,
        });
        write(dir.path(), json!({"benchmark": {}}), &samples)?;
        let csv = fs::read_to_string(dir.path().join("frames.csv"))?;
        assert_eq!(csv.lines().nth(1), Some("0,1.5,16666667,100,200,300"));
        let meta: Value = serde_json::from_reader(File::open(dir.path().join("metadata.json"))?)?;
        assert_eq!(meta["benchmark"]["measured_frames"], 2);
        assert!(write(dir.path(), json!({"benchmark": {}}), &samples[1..]).is_err());
        assert_eq!(fs::read_to_string(dir.path().join("frames.csv"))?, csv);
        Ok(())
    }
}
