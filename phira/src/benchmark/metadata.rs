use serde_json::{json, Map, Value};

const RECORDED_ENV: &[&str] = &[
    "PHIRA_RENDER_BACKEND",
    "MINIQUAD_VULKAN_VALIDATION",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "VK_LOADER_DEBUG",
    "VK_INSTANCE_LAYERS",
    "VK_LOADER_LAYERS_ENABLE",
    "MESA_VK_DEVICE_SELECT",
    "MESA_GL_VERSION_OVERRIDE",
    "MESA_SHADER_CACHE_DISABLE",
    "__GL_THREADED_OPTIMIZATIONS",
    "NVIDIA_TF32_OVERRIDE",
];

pub fn build_info() -> Value {
    let features: Vec<&str> = option_env!("BUILD_FEATURES")
        .unwrap_or("")
        .split(',')
        .filter(|feature| !feature.is_empty())
        .collect();
    json!({
        "profile": option_env!("BUILD_PROFILE").unwrap_or("unknown"),
        "debug_assertions": cfg!(debug_assertions),
        "rustc": option_env!("BUILD_RUSTC").unwrap_or("unknown"),
        "target": option_env!("BUILD_TARGET").unwrap_or("unknown"),
        "dirty": option_env!("BUILD_DIRTY").unwrap_or("unknown") == "true",
        "features": features,
    })
}

pub fn host_info() -> Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "os_version": os_version(),
        "cpu": cpu_model(),
        "logical_cpus": std::thread::available_parallelism().map(|count| count.get()).unwrap_or(0),
        "hags": hags_info(),
    })
}

pub fn env_info() -> Value {
    let mut values = Map::new();
    for key in RECORDED_ENV {
        if let Some(value) = std::env::var_os(key) {
            values.insert((*key).to_owned(), Value::String(value.to_string_lossy().into_owned()));
        }
    }
    let mut keys: Vec<String> = values.keys().cloned().collect();
    keys.sort();
    let sorted = keys.into_iter().filter_map(|key| values.remove(&key).map(|value| (key, value))).collect();
    Value::Object(sorted)
}

#[cfg(target_os = "windows")]
fn reg_query(key: &str, value: Option<&str>) -> Option<String> {
    let mut command = std::process::Command::new("reg");
    command.args(["query", key]);
    if let Some(value) = value {
        command.args(["/v", value]);
    }
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(any(target_os = "windows", test))]
fn parse_hex_u32(value: &str) -> Option<u32> {
    let digits = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value);
    u32::from_str_radix(digits, 16).ok()
}

#[cfg(any(target_os = "windows", test))]
fn parse_reg_value(output: &str, name: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(head) = trimmed.get(..name.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(name) {
            continue;
        }
        let rest = trimmed[name.len()..].trim_start();
        let Some((_, after_type)) = rest.split_once("REG_") else {
            continue;
        };
        let mut parts = after_type.splitn(2, |character: char| character.is_whitespace());
        let _kind = parts.next()?;
        let data = parts.next()?.trim();
        if !data.is_empty() {
            return Some(data.to_owned());
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn os_version() -> String {
    const KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    if let Some(output) = reg_query(KEY, None) {
        let product = parse_reg_value(&output, "ProductName");
        let release = parse_reg_value(&output, "DisplayVersion");
        let build = parse_reg_value(&output, "CurrentBuildNumber");
        let ubr = parse_reg_value(&output, "UBR");
        if product.is_some() || build.is_some() {
            let build_number = build.as_deref().and_then(|build| build.parse::<u32>().ok());
            let mut version = product.unwrap_or_else(|| "Windows".to_owned());
            // Windows 11 still reports ProductName = "Windows 10 ..." in this key.
            if build_number.is_some_and(|build| build >= 22000) && version.starts_with("Windows 10") {
                version = version.replacen("Windows 10", "Windows 11", 1);
            }
            if let Some(release) = release {
                version.push(' ');
                version.push_str(&release);
            }
            if let Some(build) = build {
                version.push_str(" (build ");
                version.push_str(&build);
                if let Some(ubr) = ubr {
                    version.push('.');
                    match parse_hex_u32(&ubr) {
                        Some(ubr) => version.push_str(&ubr.to_string()),
                        None => version.push_str(&ubr),
                    }
                }
                version.push(')');
            }
            return version;
        }
    }
    std::env::var("OS").unwrap_or_else(|_| "Windows".to_owned())
}

#[cfg(target_os = "windows")]
fn cpu_model() -> String {
    const KEY: &str = r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0";
    if let Some(output) = reg_query(KEY, Some("ProcessorNameString")) {
        if let Some(value) = parse_reg_value(&output, "ProcessorNameString") {
            return value;
        }
    }
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(target_os = "windows")]
fn hags_info() -> Value {
    const KEY: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers";
    if let Some(output) = reg_query(KEY, Some("HwSchMode")) {
        if let Some(data) = parse_reg_value(&output, "HwSchMode") {
            if let Some(value) = parse_hex_u32(&data) {
                return json!({"registry_value": value, "enabled": value == 2});
            }
        }
    }
    Value::Null
}

#[cfg(target_os = "linux")]
fn os_version() -> String {
    let os = std::fs::read_to_string("/etc/os-release").ok().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME=").map(|value| value.trim_matches('"').to_owned()))
    });
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|value| value.trim().to_owned());
    match (os, kernel) {
        (Some(os), Some(kernel)) => format!("{os} (kernel {kernel})"),
        (Some(os), None) => os,
        (None, Some(kernel)) => format!("Linux (kernel {kernel})"),
        (None, None) => "Linux".to_owned(),
    }
}

#[cfg(target_os = "linux")]
fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("model name")
                    .and_then(|rest| rest.split_once(':').map(|(_, value)| value.trim().to_owned()))
            })
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

#[cfg(target_os = "linux")]
fn hags_info() -> Value {
    Value::Null
}

#[cfg(target_os = "macos")]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(target_os = "macos")]
fn os_version() -> String {
    let product = command_output("sw_vers", &["-productVersion"]);
    let kernel = command_output("uname", &["-r"]);
    match (product, kernel) {
        (Some(product), Some(kernel)) => format!("macOS {product} (kernel {kernel})"),
        (Some(product), None) => format!("macOS {product}"),
        (None, Some(kernel)) => format!("macOS (kernel {kernel})"),
        (None, None) => "macOS".to_owned(),
    }
}

#[cfg(target_os = "macos")]
fn cpu_model() -> String {
    command_output("sysctl", &["-n", "machdep.cpu.brand_string"]).unwrap_or_else(|| "unknown".to_owned())
}

#[cfg(target_os = "macos")]
fn hags_info() -> Value {
    Value::Null
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn os_version() -> String {
    std::env::consts::OS.to_owned()
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn cpu_model() -> String {
    "unknown".to_owned()
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn hags_info() -> Value {
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_registry_value_lines() {
        let output = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\r\n    ProductName    REG_SZ    Windows 11 Pro\r\n    CurrentBuildNumber    REG_SZ    26200\r\n    UBR    REG_DWORD    0x1a2b\r\n";
        assert_eq!(parse_reg_value(output, "ProductName").as_deref(), Some("Windows 11 Pro"));
        assert_eq!(parse_reg_value(output, "CurrentBuildNumber").as_deref(), Some("26200"));
        assert_eq!(parse_reg_value(output, "UBR").as_deref(), Some("0x1a2b"));
        assert_eq!(parse_reg_value(output, "Missing"), None);
        assert_eq!(parse_hex_u32("0x1a2b"), Some(0x1a2b));
        assert_eq!(parse_hex_u32("2"), Some(2));
        assert_eq!(parse_hex_u32("nope"), None);
    }

    #[test]
    fn build_info_exposes_reproducibility_fields() {
        let build = build_info();
        assert!(build["profile"].is_string());
        assert!(build["rustc"].is_string());
        assert!(build["target"].is_string());
        assert!(build["features"].is_array());
        assert!(build["dirty"].is_boolean());
        assert!(build["debug_assertions"].is_boolean());
    }

    #[test]
    fn env_info_only_records_allowlisted_keys() {
        let env = env_info();
        for key in env.as_object().unwrap().keys() {
            assert!(RECORDED_ENV.contains(&key.as_str()), "unexpected key {key}");
        }
    }
}
