fn main() {
    #[cfg(all(feature = "benchmark", any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    if matches!(std::env::args().nth(1).as_deref(), Some("--benchmark" | "--benchmark-config")) {
        if let Err(err) = phira::benchmark::run() {
            eprintln!("Benchmark failed: {err:#}");
            std::process::exit(1);
        }
        return;
    }

    // Deeplink support
    for arg in std::env::args().skip(1) {
        let arg = arg.trim().to_owned();
        if arg.contains("://") {
            phira::deeplink::set_deeplink(arg);
            break;
        }
    }
    phira::quad_main();
}
