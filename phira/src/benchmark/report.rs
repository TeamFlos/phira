use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
};

pub struct Sample {
    pub chart_time_s: f64,
    pub frame_ns: u64,
    pub update_ns: u64,
    pub render_cpu_ns: u64,
    pub yield_ns: u64,
}

fn summarize(samples: &mut [Sample]) -> Value {
    samples.sort_unstable_by_key(|s| s.frame_ns);
    let count = samples.len();
    let elapsed: u64 = samples.iter().map(|s| s.frame_ns).sum();
    let over_budget = |hz: u64| count - samples.partition_point(|s| s.frame_ns <= 1_000_000_000u64 / hz);
    let percentile = |permille: usize| samples[(count * permille).div_ceil(1000) - 1].frame_ns;
    let mean = elapsed as f64 / count as f64;
    json!({
        "frames": count,
        "elapsed_ns": elapsed,
        "average_fps": 1e9 / mean,
        "mean_frame_ns": mean,
        "p50_ns": percentile(500),
        "p95_ns": percentile(950),
        "p99_ns": percentile(990),
        "p99_9_ns": percentile(999),
        "worst_frame_ns": samples[count - 1].frame_ns,
        "frames_over_budget": {"120hz": over_budget(120), "60hz": over_budget(60), "30hz": over_budget(30)},
    })
}

pub fn write(output: &Path, metadata: &Value, samples: &mut [Sample]) -> Result<()> {
    fs::create_dir_all(output)?;
    let mut csv = BufWriter::new(File::create_new(output.join("frames.csv")).context("create frames.csv (use a fresh output directory)")?);
    writeln!(csv, "frame,chart_time_s,frame_ns,update_ns,render_cpu_ns,other_ns,yield_ns")?;
    for (index, s) in samples.iter().enumerate() {
        let other = s.frame_ns - s.update_ns - s.render_cpu_ns - s.yield_ns;
        writeln!(csv, "{index},{},{},{},{},{other},{}", s.chart_time_s, s.frame_ns, s.update_ns, s.render_cpu_ns, s.yield_ns)?;
    }
    csv.flush()?;
    File::create_new(output.join("metadata.json"))?.write_all(&serde_json::to_vec_pretty(metadata)?)?;

    // Publish the completion marker only once all files have been written successfully.
    let summary = serde_json::to_string_pretty(&summarize(samples))?;
    let mut file = tempfile::NamedTempFile::new_in(output)?;
    file.write_all(summary.as_bytes())?;
    file.persist_noclobber(output.join("summary.json"))?;
    println!("{summary}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_frame_order_and_uses_exact_refresh_budgets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut samples = [16_666_667, 8_333_333, 16_666_666, 8_333_334].map(|frame_ns| Sample {
            chart_time_s: 1.5,
            frame_ns,
            update_ns: 100,
            render_cpu_ns: 200,
            yield_ns: 300,
        });
        write(dir.path(), &json!({}), &mut samples)?;
        let csv = fs::read_to_string(dir.path().join("frames.csv"))?;
        assert_eq!(csv.lines().nth(1), Some("0,1.5,16666667,100,200,16666067,300"));
        let summary: Value = serde_json::from_reader(File::open(dir.path().join("summary.json"))?)?;
        assert_eq!(summary["average_fps"], 80.);
        assert_eq!(summary["p50_ns"], 8_333_334);
        assert_eq!(summary["p99_ns"], 16_666_667);
        assert_eq!(summary["frames_over_budget"], json!({"120hz": 3, "60hz": 1, "30hz": 0}));
        assert!(write(dir.path(), &json!({}), &mut samples).is_err());
        assert_eq!(fs::read_to_string(dir.path().join("frames.csv"))?, csv);
        Ok(())
    }
}
