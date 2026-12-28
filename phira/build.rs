fn git_stdout(args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = std::str::from_utf8(&output.stdout).ok()?.trim().to_string();
    if stdout.is_empty() {
        None
    } else {
        Some(stdout)
    }
}

fn version_string(v: &str, g: &str) -> String {
    let build_id = std::env::var("BUILD_ID").unwrap_or_default();
    let build_id = build_id.trim();
    if build_id.is_empty() {
        format!("{} ({})", v, g)
    } else {
        format!("{} ({}, {})", v, g, build_id)
    }
}

fn rustc_version() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    std::process::Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|version| version.trim().to_owned())
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn enabled_features() -> String {
    let mut features: Vec<String> = std::env::vars()
        .filter_map(|(key, _)| key.strip_prefix("CARGO_FEATURE_").map(|name| name.to_ascii_lowercase()))
        .collect();
    features.sort();
    features.join(",")
}

fn main() {
    dotenv_build::output(dotenv_build::Config::default()).unwrap();

    // Read at build-script runtime, so restored target caches still pick up the
    // current value instead of whatever was set when the script itself was built.
    println!("cargo:rerun-if-env-changed=BUILD_ID");

    let git_dir = git_stdout(&["rev-parse", "--git-dir"]).unwrap_or_else(|| ".git".to_string());
    println!("cargo:rerun-if-changed={}/HEAD", git_dir);
    println!("cargo:rerun-if-changed={}/packed-refs", git_dir);

    if let Some(ref_path) = git_stdout(&["symbolic-ref", "-q", "HEAD"]) {
        println!("cargo:rerun-if-changed={}/{}", git_dir, ref_path);
    }

    let git_hash = git_stdout(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=VERSION_STRING={}", version_string(env!("CARGO_PKG_VERSION"), &git_hash));
    if std::env::var_os("CARGO_FEATURE_BENCHMARK").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed={}/index", git_dir);
    println!("cargo:rustc-env=BUILD_PROFILE={}", std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_owned()));
    println!("cargo:rustc-env=BUILD_TARGET={}", std::env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned()));
    println!("cargo:rustc-env=BUILD_RUSTC={}", rustc_version());
    println!("cargo:rustc-env=BUILD_FEATURES={}", enabled_features());
    println!("cargo:rustc-env=BUILD_DIRTY={}", git_stdout(&["status", "--porcelain"]).is_some());
}
