use crate::state::{AppRecord, UserSettings};
use regex::RegexBuilder;

const SYSTEM: &[&str] = &[
    "windows desktop runtime",
    "windows app runtime",
    "windows sdk",
    "windows app sdk",
    "windows subsystem for linux update",
    "windows performance toolkit",
    "windows assessment toolkit",
    "windows universal c runtime",
    "windows sdk desktop tools",
    "windows sdk redistributable",
    "language pack",
    "local experience pack",
    "language feature",
    "speech pack",
    "handwriting pack",
    "hevc video extension",
    "vp9 video extension",
    "av1 video extension",
    "widgets platform",
    "windows terminal framework",
    "windows terminal component",
    "appx packaging",
    "microsoft edge update",
    "microsoft edge webview",
    "webview2",
    "update for",
    "windows update",
    "directx runtime",
    "windows feature experience pack",
    "windows widgets",
    "windows subsystem internal",
    "appx framework",
];

const DRIVERS: &[&str] = &[
    "device driver",
    "windows driver",
    "driver package",
    "driver software",
    "firmware update",
    "nvidia graphics driver",
    "amd display driver",
    "intel graphics driver",
    "realtek audio driver",
    "bluetooth driver",
    "chipset driver",
    "acpi driver",
    "oem driver",
];

const DEV_RUNTIMES: &[&str] = &[
    "visual c++",
    "vc++",
    "redistributable",
    ".net",
    "asp.net core",
    "runtime",
    "sdk component",
    "sdk platform",
    "sdk tools",
    "targeting pack",
    "reference assemblies",
    "msbuild",
    "clickonce",
    "bootstrapper",
    "visual studio build tools",
    "visual studio workload",
    "visual studio targeting pack",
    "visual studio installer",
    "visual studio tools",
    "visual studio test agent",
];

const BUILT_IN_ALLOWLIST: &[&str] = &[
    "visual studio code",
    "vscode",
    "microsoft powertoys",
    "windows terminal",
];

pub fn filtered_reason(app: &AppRecord, settings: &UserSettings) -> Option<String> {
    let name = app.name.to_lowercase();
    let exe = app
        .executable_path
        .as_deref()
        .or(app.icon_path.as_deref())
        .unwrap_or("")
        .to_lowercase();
    let file = std::path::Path::new(&exe)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("");
    let normalized = normalize_name(&name);
    let allowlisted = BUILT_IN_ALLOWLIST
        .iter()
        .any(|entry| normalized == normalize_name(entry))
        || matches_any(
            &name,
            &settings
                .allowlist
                .iter()
                .chain(settings.driver_allowlist.iter())
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
    if allowlisted {
        return None;
    }
    if file.starts_with("unins") && file.ends_with(".exe") {
        return Some("Uninstaller helper".into());
    }
    if [
        "crashpad",
        "crashhandler",
        "werfault",
        "updater",
        "update.exe",
        "helper",
        "bootstrapper",
        "installer",
        "redist",
        "vcredist",
        "vc_redist",
    ]
    .iter()
    .any(|needle| file.contains(needle))
    {
        return Some("Installer or helper binary".into());
    }
    if name.starts_with("kb") && name[2..].chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Some("Windows update package".into());
    }
    if settings.hide_system_packages {
        if let Some(term) = SYSTEM.iter().find(|term| name.contains(**term)) {
            return Some(format!("Windows / WinRT package: {term}"));
        }
    }
    if settings.hide_hardware_drivers {
        if let Some(term) = DRIVERS.iter().find(|term| name.contains(**term)) {
            return Some(format!("Hardware / OEM driver: {term}"));
        }
    }
    if settings.hide_dev_runtimes {
        if let Some(term) = DEV_RUNTIMES.iter().find(|term| name.contains(**term)) {
            return Some(format!("Developer runtime / SDK: {term}"));
        }
    }
    if let Some(term) = settings
        .extra_blacklist
        .iter()
        .find(|term| matches_rule(&name, term))
    {
        return Some(format!("Custom filter: {term}"));
    }
    None
}

fn normalize_name(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn matches_any(value: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| matches_rule(value, term))
}
fn matches_rule(value: &str, rule: &str) -> bool {
    let rule = rule.trim();
    if rule.is_empty() {
        return false;
    }
    if let Some(pattern) = rule.strip_prefix('/').and_then(|s| s.strip_suffix('/')) {
        return RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .is_ok_and(|regex| regex.is_match(value));
    }
    value.contains(&rule.to_lowercase())
}

pub fn apply(apps: &mut [AppRecord], settings: &UserSettings) {
    for app in apps {
        app.filtered_reason = filtered_reason(app, settings);
    }
}
