use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
};

pub const SCHEMA_VERSION: u32 = 2;

pub struct Sample {
    pub chart_time_s: f64,
    pub frame_ns: u64,
    pub update_ns: u64,
    pub render_cpu_ns: u64,
    pub yield_ns: u64,
}

fn t_critical_95(degrees_of_freedom: usize) -> f64 {
    match degrees_of_freedom {
        0 | 1 => 12.7062,
        2 => 4.3027,
        3 => 3.1824,
        4 => 2.7764,
        5 => 2.5706,
        6 => 2.4469,
        7 => 2.3646,
        8 => 2.3060,
        9 => 2.2622,
        10 => 2.2281,
        11 => 2.2010,
        12 => 2.1788,
        13 => 2.1604,
        14 => 2.1448,
        15 => 2.1314,
        16 => 2.1199,
        17 => 2.1098,
        18 => 2.1009,
        19 => 2.0930,
        20 => 2.0860,
        21 => 2.0796,
        22 => 2.0739,
        23 => 2.0687,
        24 => 2.0639,
        25 => 2.0595,
        26 => 2.0555,
        27 => 2.0518,
        28 => 2.0484,
        29 => 2.0452,
        30 => 2.0423,
        31..=40 => 2.0211,
        41..=60 => 2.0003,
        61..=120 => 1.9800,
        _ => 1.9600,
    }
}

fn sample_stddev(values: &[f64], mean: f64) -> f64 {
    if values.len() < 2 {
        return 0.;
    }
    let variance = values.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64;
    variance.sqrt()
}

fn mean_ci95(values: &[f64], mean: f64, stddev: f64) -> [f64; 2] {
    if values.len() < 2 {
        return [mean, mean];
    }
    let margin = t_critical_95(values.len() - 1) * stddev / (values.len() as f64).sqrt();
    [(mean - margin).max(0.), mean + margin]
}

fn max_consecutive_over_budget(samples: &[Sample], hz: u64) -> u64 {
    let budget = 1_000_000_000u64 / hz;
    let mut current = 0u64;
    let mut maximum = 0u64;
    for sample in samples {
        if sample.frame_ns > budget {
            current += 1;
            maximum = maximum.max(current);
        } else {
            current = 0;
        }
    }
    maximum
}

fn summarize(samples: &mut [Sample]) -> Value {
    let count = samples.len();
    let elapsed: u64 = samples.iter().map(|sample| sample.frame_ns).sum();
    let mean = elapsed as f64 / count as f64;
    let chart_start = samples.first().map(|sample| sample.chart_time_s);
    let chart_end = samples.last().map(|sample| sample.chart_time_s);
    let max_consecutive = json!({
        "120hz": max_consecutive_over_budget(samples, 120),
        "60hz": max_consecutive_over_budget(samples, 60),
        "30hz": max_consecutive_over_budget(samples, 30),
    });

    samples.sort_unstable_by_key(|sample| sample.frame_ns);
    let percentile = |permille: usize| samples[(count * permille).div_ceil(1000) - 1].frame_ns;
    let over_budget = |hz: u64| count - samples.partition_point(|sample| sample.frame_ns <= 1_000_000_000u64 / hz);
    let values: Vec<f64> = samples.iter().map(|sample| sample.frame_ns as f64).collect();
    let stddev = sample_stddev(&values, mean);
    let ci = mean_ci95(&values, mean, stddev);

    let p25 = percentile(250);
    let p50 = percentile(500);
    let p75 = percentile(750);
    let p95 = percentile(950);
    let p99 = percentile(990);
    let p99_9 = percentile(999);
    let q1 = p25 as f64;
    let q3 = p75 as f64;
    let iqr = p75 - p25;
    let lower_fence = q1 - 1.5 * iqr as f64;
    let upper_fence = q3 + 1.5 * iqr as f64;
    let outliers = values.iter().filter(|value| **value < lower_fence || **value > upper_fence).count();

    let mut deviations: Vec<f64> = values.iter().map(|value| (value - p50 as f64).abs()).collect();
    deviations.sort_by(f64::total_cmp);
    let mad = deviations[(count * 500).div_ceil(1000) - 1];

    let trim = (count as f64 * 0.01).floor() as usize;
    let trimmed_mean = if trim * 2 >= count {
        mean
    } else {
        values[trim..count - trim].iter().sum::<f64>() / (count - 2 * trim) as f64
    };

    let worst_frames: Vec<Value> = samples
        .iter()
        .rev()
        .take(5)
        .map(|sample| json!({"chart_time_s": sample.chart_time_s, "frame_ns": sample.frame_ns}))
        .collect();

    let mut warnings = Vec::new();
    if count < 100 {
        warnings.push("fewer than 100 frames: p99 is unreliable".to_owned());
    }
    if count < 1000 {
        warnings.push("fewer than 1000 frames: p99.9 is unreliable".to_owned());
    }

    json!({
        "schema_version": SCHEMA_VERSION,
        "frames": count,
        "elapsed_ns": elapsed,
        "average_fps": 1e9 / mean,
        "min_frame_ns": samples[0].frame_ns,
        "mean_frame_ns": mean,
        "p25_ns": p25,
        "p50_ns": p50,
        "p75_ns": p75,
        "p95_ns": p95,
        "p99_ns": p99,
        "p99_9_ns": p99_9,
        "worst_frame_ns": samples[count - 1].frame_ns,
        "iqr_ns": iqr,
        "stddev_frame_ns": stddev,
        "rsd_percent": if mean > 0. { stddev / mean * 100. } else { 0. },
        "mean_ci95_ns": ci,
        "trimmed_mean_ns": trimmed_mean,
        "mad_ns": mad,
        "fps_1pct_low": 1e9 / p99 as f64,
        "fps_0p1pct_low": 1e9 / p99_9 as f64,
        "outliers_tukey": outliers,
        "outlier_percent": outliers as f64 * 100. / count as f64,
        "frames_over_budget": {"120hz": over_budget(120), "60hz": over_budget(60), "30hz": over_budget(30)},
        "max_consecutive_over_budget": max_consecutive,
        "worst_frames": worst_frames,
        "chart_start_s": chart_start,
        "chart_end_s": chart_end,
        "chart_span_s": match (chart_start, chart_end) {
            (Some(start), Some(end)) => Some(end - start),
            _ => None,
        },
        "warnings": warnings,
    })
}

fn describe_run_values(values: &[f64]) -> Value {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let count = sorted.len();
    let mean = sorted.iter().sum::<f64>() / count as f64;
    let median = if count.is_multiple_of(2) {
        (sorted[count / 2 - 1] + sorted[count / 2]) / 2.
    } else {
        sorted[count / 2]
    };
    let stddev = sample_stddev(&sorted, mean);
    let rsd_percent = if mean != 0. { stddev / mean * 100. } else { 0. };
    let ci = mean_ci95(&sorted, mean, stddev);
    json!({
        "mean": mean,
        "median": median,
        "stddev": stddev,
        "rsd_percent": rsd_percent,
        "min": sorted[0],
        "max": sorted[count - 1],
        "ci95": ci,
    })
}

pub fn aggregate_runs(summaries: &[Value], metadata: &[Value]) -> Result<Value> {
    ensure!(!summaries.is_empty(), "no benchmark runs to aggregate");
    ensure!(summaries.len() == metadata.len(), "summary and metadata counts differ");
    const METRICS: &[&str] = &["average_fps", "mean_frame_ns", "p50_ns", "p95_ns", "p99_ns", "p99_9_ns", "worst_frame_ns"];
    let mut metrics = Map::new();
    let mut warnings = Vec::new();
    if summaries.len() < 3 {
        warnings.push(format!("only {} runs measured; at least 3 runs are recommended", summaries.len()));
    }
    for (index, summary) in summaries.iter().enumerate() {
        if let Some(run_warnings) = summary.get("warnings").and_then(Value::as_array) {
            for warning in run_warnings {
                if let Some(text) = warning.as_str() {
                    warnings.push(format!("run {}: {text}", index + 1));
                }
            }
        }
    }
    for (index, run_metadata) in metadata.iter().enumerate() {
        if let Some(events) = run_metadata.pointer("/benchmark/window_pause_events").and_then(Value::as_u64) {
            if events > 0 {
                warnings.push(format!("run {} observed {events} window pause event(s) (possible focus loss)", index + 1));
            }
        }
    }
    let total_frames: u64 = summaries.iter().filter_map(|summary| summary.get("frames").and_then(Value::as_u64)).sum();
    for &metric in METRICS {
        let mut values = Vec::with_capacity(summaries.len());
        for (index, summary) in summaries.iter().enumerate() {
            let value = summary
                .get(metric)
                .and_then(Value::as_f64)
                .with_context(|| format!("run {} summary is missing numeric metric {metric}", index + 1))?;
            values.push(value);
        }
        let stats = describe_run_values(&values);
        if stats["rsd_percent"].as_f64().is_some_and(|rsd| rsd > 10.) {
            warnings.push(format!("run-to-run RSD exceeds 10% for {metric}"));
        }
        metrics.insert(metric.to_owned(), stats);
    }
    let per_run: Vec<Value> = summaries
        .iter()
        .zip(metadata.iter())
        .enumerate()
        .map(|(index, (summary, metadata))| {
            json!({
                "run": index + 1,
                "directory": format!("run-{:02}", index + 1),
                "summary": summary,
                "metadata": metadata,
            })
        })
        .collect();
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "runs": summaries.len(),
        "total_frames": total_frames,
        "metrics": metrics,
        "warnings": warnings,
        "per_run": per_run,
    }))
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

    fn summary_with_average(average_fps: f64, frames: u64) -> Value {
        let frame_ns = 1e9 / average_fps;
        json!({
            "frames": frames,
            "average_fps": average_fps,
            "mean_frame_ns": frame_ns,
            "p50_ns": frame_ns,
            "p95_ns": frame_ns,
            "p99_ns": frame_ns,
            "p99_9_ns": frame_ns,
            "worst_frame_ns": frame_ns,
        })
    }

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
        assert_eq!(summary["schema_version"], SCHEMA_VERSION);
        assert_eq!(summary["average_fps"], 80.);
        assert_eq!(summary["min_frame_ns"], 8_333_333);
        assert_eq!(summary["p25_ns"], 8_333_333);
        assert_eq!(summary["p50_ns"], 8_333_334);
        assert_eq!(summary["p75_ns"], 16_666_666);
        assert_eq!(summary["p99_ns"], 16_666_667);
        assert_eq!(summary["worst_frame_ns"], 16_666_667);
        assert_eq!(summary["iqr_ns"], 8_333_333);
        assert_eq!(summary["frames_over_budget"], json!({"120hz": 3, "60hz": 1, "30hz": 0}));
        assert_eq!(summary["outliers_tukey"], 0);
        assert!(summary["warnings"].as_array().is_some_and(|warnings| warnings.len() == 2));
        assert!(write(dir.path(), &json!({}), &mut samples).is_err());
        assert_eq!(fs::read_to_string(dir.path().join("frames.csv"))?, csv);
        Ok(())
    }

    #[test]
    fn reports_outliers_worst_frames_and_consecutive_budget_runs() {
        let mut samples: Vec<Sample> = [10_000u64, 10_000, 40_000_000, 10_000, 10_000, 10_000]
            .into_iter()
            .enumerate()
            .map(|(index, frame_ns)| Sample {
                chart_time_s: index as f64,
                frame_ns,
                update_ns: 0,
                render_cpu_ns: 0,
                yield_ns: 0,
            })
            .collect();
        let summary = summarize(&mut samples);
        assert_eq!(summary["outliers_tukey"], 1);
        assert_eq!(summary["outlier_percent"], 100. / 6.);
        assert_eq!(summary["max_consecutive_over_budget"], json!({"120hz": 1, "60hz": 1, "30hz": 1}));
        assert_eq!(summary["worst_frames"][0]["chart_time_s"], 2.0);
        assert_eq!(summary["worst_frames"][0]["frame_ns"], 40_000_000);
        assert_eq!(summary["chart_start_s"], 0.0);
        assert_eq!(summary["chart_end_s"], 5.0);
        assert_eq!(summary["chart_span_s"], 5.0);
    }

    #[test]
    fn aggregates_repeated_runs_and_flags_high_rsd() -> Result<()> {
        let summaries = vec![
            summary_with_average(100., 100),
            summary_with_average(110., 100),
            summary_with_average(120., 100),
        ];
        let metadata = vec![json!({"x": 1}), json!({"x": 2}), json!({"x": 3})];
        let aggregate = aggregate_runs(&summaries, &metadata)?;
        assert_eq!(aggregate["runs"], 3);
        assert_eq!(aggregate["total_frames"], 300);
        assert_eq!(aggregate["metrics"]["average_fps"]["mean"], 110.);
        assert_eq!(aggregate["metrics"]["average_fps"]["median"], 110.);
        assert_eq!(aggregate["metrics"]["average_fps"]["min"], 100.);
        assert_eq!(aggregate["metrics"]["average_fps"]["max"], 120.);
        let rsd = aggregate["metrics"]["average_fps"]["rsd_percent"].as_f64().unwrap();
        assert!((rsd - 10. / 110. * 100.).abs() < 1e-6);
        assert!(aggregate["warnings"].as_array().unwrap().is_empty());
        assert_eq!(aggregate["per_run"][2]["run"], 3);
        assert_eq!(aggregate["per_run"][2]["metadata"]["x"], 3);

        let noisy = vec![
            summary_with_average(100., 10),
            summary_with_average(300., 10),
            summary_with_average(500., 10),
        ];
        let aggregate = aggregate_runs(&noisy, &metadata)?;
        assert!(aggregate["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().is_some_and(|warning| warning.contains("RSD exceeds 10%"))));
        Ok(())
    }

    #[test]
    fn aggregate_warns_when_fewer_than_three_runs() -> Result<()> {
        let summaries = vec![summary_with_average(100., 10), summary_with_average(100., 10)];
        let metadata = vec![json!({}), json!({})];
        let aggregate = aggregate_runs(&summaries, &metadata)?;
        assert!(aggregate["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().is_some_and(|warning| warning.contains("at least 3 runs"))));
        Ok(())
    }

    #[test]
    fn aggregate_warns_about_window_pause_events_and_percentile_warnings() -> Result<()> {
        let mut summaries = vec![summary_with_average(100., 10); 3];
        summaries[0]["warnings"] = json!(["fewer than 1000 frames: p99.9 is unreliable"]);
        let metadata = vec![
            json!({"benchmark": {"window_pause_events": 2}}),
            json!({"benchmark": {"window_pause_events": 0}}),
            json!({"benchmark": {"window_pause_events": 0}}),
        ];
        let aggregate = aggregate_runs(&summaries, &metadata)?;
        let warnings = aggregate["warnings"].as_array().unwrap();
        assert!(warnings
            .iter()
            .any(|warning| warning.as_str().is_some_and(|warning| warning.contains("window pause event"))));
        assert!(warnings
            .iter()
            .any(|warning| warning.as_str().is_some_and(|warning| warning.contains("run 1: fewer than 1000 frames"))));
        Ok(())
    }
}
