use crate::{
    filter,
    state::{AppRecord, DiscoveredApp, GithubCacheEntry, UserSettings},
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use walkdir::WalkDir;

#[derive(Clone, Debug)]
struct FoundApp(AppRecord);

fn source_enabled(settings: &UserSettings, source: &str) -> bool {
    settings
        .enabled_sources
        .iter()
        .any(|enabled| enabled == source)
}

pub fn populate_winget_repo_hints(
    apps: &mut [AppRecord],
    cache: &mut HashMap<String, GithubCacheEntry>,
    max_queries: usize,
) {
    const REFRESH_SECONDS: u64 = 30 * 24 * 60 * 60;
    let mut queried = 0usize;
    let now = crate::state::now_unix();
    for app in apps
        .iter_mut()
        .filter(|app| app.source == "winget" && app.github_repo.is_none())
    {
        let Some(id) = app.winget_id.as_deref() else {
            continue;
        };
        let key = format!("offline:winget:{}", id.to_lowercase());
        if let Some(entry) = cache
            .get(&key)
            .filter(|entry| now.saturating_sub(entry.offline_checked_at) < REFRESH_SECONDS)
        {
            app.github_repo = entry.offline_repo.clone();
            continue;
        }
        if queried >= max_queries {
            continue;
        }
        queried += 1;
        let output = run("winget", &["show", "--id", id, "--disable-interactivity"]);
        let repo = parse_winget_repo_hint(&output);
        let entry = cache.entry(key).or_default();
        entry.offline_repo = repo.clone();
        entry.offline_checked_at = now;
        app.github_repo = repo;
    }
}

fn parse_winget_repo_hint(output: &str) -> Option<String> {
    for line in output.lines() {
        let Some((label, value)) = line.split_once(':') else {
            continue;
        };
        let label = label.trim().to_lowercase();
        if [
            "homepage",
            "publisher url",
            "package url",
            "packageurl",
            "publisherurl",
        ]
        .contains(&label.as_str())
        {
            if let Some(repo) = extract_github_repo(value) {
                return Some(repo);
            }
        }
    }
    None
}

pub fn discover(settings: &UserSettings) -> Vec<AppRecord> {
    let mut found = Vec::new();
    let winget = if source_enabled(settings, "winget") {
        parse_winget(&run(
            "winget",
            &[
                "list",
                "--source",
                "winget",
                "--accept-source-agreements",
                "--disable-interactivity",
            ],
        ))
    } else {
        Vec::new()
    };
    let upgrades = if source_enabled(settings, "winget") {
        parse_winget(&run(
            "winget",
            &[
                "upgrade",
                "--source",
                "winget",
                "--accept-source-agreements",
                "--disable-interactivity",
            ],
        ))
    } else {
        Vec::new()
    };
    let upgrade_map: HashMap<String, String> = upgrades
        .into_iter()
        .filter_map(|a| {
            let available = a.available?;
            if invalid_available(&available) || available.eq_ignore_ascii_case(&a.version) {
                None
            } else {
                Some((a.id.to_lowercase(), available))
            }
        })
        .collect();
    for app in winget {
        let latest = upgrade_map
            .get(&app.id.to_lowercase())
            .cloned()
            .or(app.available.clone());
        let update_status = match latest.as_deref() {
            Some(v) if !invalid_available(v) && !v.eq_ignore_ascii_case(&app.version) => {
                "update_available"
            }
            _ => "unknown",
        };
        found.push(FoundApp(AppRecord {
            name: app.name,
            version: app.version,
            source: "winget".into(),
            source_detail: "WinGet".into(),
            winget_id: Some(app.id),
            latest_version: latest,
            update_status: update_status.into(),
            ..Default::default()
        }));
    }

    if source_enabled(settings, "registry") {
        for app in read_uninstall_registry() {
            found.push(FoundApp(app));
        }
    }
    for app in read_optional_managers(settings) {
        found.push(FoundApp(app));
    }
    if source_enabled(settings, "portable") {
        for app in scan_portable(settings) {
            found.push(FoundApp(app));
        }
    }
    if settings.include_appx && source_enabled(settings, "appx") {
        for app in scan_appx(settings) {
            found.push(FoundApp(app));
        }
    }

    let mut merged: HashMap<String, AppRecord> = HashMap::new();
    for candidate in found {
        let mut app = candidate.0;
        app.name = app.name.trim().to_string();
        app.version = app.version.trim().to_string();
        if app.name.is_empty() {
            continue;
        }
        app.id = app_id(&app.name, &app.version);
        let key = format!(
            "{}\n{}",
            normalize(&app.name),
            normalize_version(&app.version)
        );
        match merged.get_mut(&key) {
            Some(existing) => merge(existing, app),
            None => {
                merged.insert(key, app);
            }
        }
    }
    let mut apps: Vec<_> = merged.into_values().collect();
    filter::apply(&mut apps, settings);
    apps.sort_by_key(|a| (a.filtered_reason.is_some(), a.name.to_lowercase()));
    apps
}

pub fn find_es_exe(configured: Option<&str>) -> Result<PathBuf, String> {
    let exe_name = if cfg!(windows) { "es.exe" } else { "es" };
    let configured = configured
        .map(|value| value.trim().trim_matches(['"', '\'']).trim())
        .filter(|value| !value.is_empty());
    let mut configured_issue = None;
    if let Some(configured) = configured {
        let configured = PathBuf::from(expand_environment(configured));
        if configured.is_file() {
            return Ok(configured);
        }
        configured_issue = Some(format!(
            "Saved es.exe path does not point to a file: {}",
            configured.display()
        ));
    }
    let path_candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|folder| folder.join(exe_name))
        .collect();
    if let Some(found) = path_candidates.iter().find(|candidate| candidate.is_file()) {
        return Ok(found.clone());
    }
    let mut candidates = Vec::new();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let program_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    if let Some(local) = &local {
        candidates.push(local.join(r"Microsoft\WindowsApps").join(exe_name));
        candidates.push(local.join(r"Programs\Everything").join(exe_name));
        let winget_packages = local.join(r"Microsoft\WinGet\Packages");
        if winget_packages.is_dir() {
            for entry in WalkDir::new(&winget_packages)
                .max_depth(6)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if entry.file_type().is_file()
                    && entry
                        .file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(exe_name)
                {
                    candidates.push(entry.path().to_path_buf());
                }
            }
        }
    }
    if let Some(program) = &program {
        candidates.push(program.join("Everything").join(exe_name));
    }
    if let Some(program_x86) = &program_x86 {
        candidates.push(program_x86.join("Everything").join(exe_name));
    }
    if let Some(profile) = &profile {
        for folder in [
            "bin",
            "Apps",
            r"Apps\Everything",
            r"scoop\apps\es\current",
            r"scoop\apps\everything-cli\current",
        ] {
            candidates.push(profile.join(folder).join(exe_name));
        }
    }
    candidates.push(PathBuf::from(r"C:\Tools").join(exe_name));
    if let Some(found) = candidates.iter().find(|candidate| candidate.is_file()) {
        return Ok(found.clone());
    }
    let path_reason = if std::env::var_os("PATH").is_some() {
        format!(
            "PATH was checked ({} directories) but no es.exe was found.",
            path_candidates.len()
        )
    } else {
        "PATH is not set, so es.exe could not be checked there.".into()
    };
    let mut reason = configured_issue.unwrap_or_else(|| "No custom es.exe path is saved.".into());
    reason.push(' ');
    reason.push_str(&path_reason);
    reason.push_str(" Common Everything folders and %LOCALAPPDATA%\\Microsoft\\WinGet\\Packages were checked; es.exe was not found.");
    Err(reason)
}

pub fn deep_scan_everything(settings: &UserSettings) -> Result<Vec<DiscoveredApp>, String> {
    if !source_enabled(settings, "everything") {
        return Err("Everything deep scanning is disabled in Settings".into());
    }
    let executable = find_es_exe(settings.everything_cli_path.as_deref())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let output_path =
        std::env::temp_dir().join(format!("installyr-es-{}-{nonce}.txt", std::process::id()));
    let result = Command::new(executable)
        .args([
            "-timeout",
            "10000",
            "-full-path",
            "-utf8-bom",
            "-export-txt",
        ])
        .arg(&output_path)
        .arg("ext:exe")
        .output()
        .map_err(|error| format!("Could not start Everything CLI: {error}"))?;
    if !result.status.success() {
        let _ = fs::remove_file(&output_path);
        return Err(match result.status.code() {
            Some(8) => "Everything must be running to use its CLI".into(),
            Some(7) => "Everything did not answer the CLI query".into(),
            _ => format!(
                "Everything CLI failed (exit {}). Start Everything and try again",
                result.status.code().unwrap_or(-1)
            ),
        });
    }
    let output = fs::read(&output_path).unwrap_or_default();
    let _ = fs::remove_file(&output_path);
    let text = String::from_utf8_lossy(&output)
        .trim_start_matches('\u{feff}')
        .to_string();
    let excluded_roots = excluded_roots();
    let mut discoveries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in text.lines() {
        let raw_path = line.trim().trim_matches('"');
        if raw_path.is_empty() {
            continue;
        }
        let path = PathBuf::from(raw_path);
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            || excluded_roots
                .iter()
                .any(|root| path_is_within(&path, root))
            || has_excluded_component(&path)
        {
            continue;
        }
        let file_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown application");
        let preliminary = AppRecord {
            name: file_name.into(),
            source: "portable".into(),
            executable_path: Some(path.to_string_lossy().to_string()),
            ..Default::default()
        };
        if filter::filtered_reason(&preliminary, settings).is_some() || is_deep_helper(&path) {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 {
            continue;
        }
        let info = version_info(&path);
        let product_name = info.product_name.clone().filter(|s| !s.trim().is_empty());
        let company_name = info.company_name.clone().filter(|s| !s.trim().is_empty());
        if metadata.len() <= 512 * 1024 && !authenticode_signed(&path) {
            continue;
        }
        let parent = path.parent().unwrap_or(Path::new(""));
        let origin_urls = origins_from_version_info(&info)
            .into_iter()
            .chain(nearby_origin_urls(parent))
            .collect::<Vec<_>>();
        let github_repo = repo_from_version_info(&info).or_else(|| repo_from_origins(&origin_urls));
        let match_hints: Vec<String> = [
            info.file_description.as_deref(),
            info.legal_copyright.as_deref(),
            info.comments.as_deref(),
            info.company_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::to_string)
        .collect();
        let app = AppRecord {
            name: product_name.unwrap_or_else(|| {
                parent
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(file_name)
                    .to_string()
            }),
            version: info
                .file_version
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default(),
            source: "portable".into(),
            source_detail: "Everything deep scan".into(),
            publisher: company_name,
            install_location: Some(parent.to_string_lossy().to_string()),
            executable_path: Some(path.to_string_lossy().to_string()),
            icon_path: Some(path.to_string_lossy().to_string()),
            github_repo: github_repo.clone(),
            origin_urls: origin_urls.clone(),
            match_hints: match_hints.clone(),
            ..Default::default()
        };
        if filter::filtered_reason(&app, settings).is_some() {
            continue;
        }
        let id = discovery_id(&path);
        if !seen.insert(id.clone()) {
            continue;
        }
        discoveries.push(DiscoveredApp {
            id,
            name: app.name,
            version: app.version,
            publisher: app.publisher,
            install_location: app.install_location,
            executable_path: path.to_string_lossy().to_string(),
            file_size: metadata.len(),
            decision: "pending".into(),
            icon_data: None,
            github_repo,
            github_suggestion: None,
            github_confidence: None,
            match_hints,
            origin_urls,
        });
    }
    Ok(discoveries)
}

pub fn merge_kept_discoveries(
    apps: &mut Vec<AppRecord>,
    discoveries: &[DiscoveredApp],
    settings: &UserSettings,
) {
    for discovery in discoveries.iter().filter(|item| item.decision == "kept") {
        let record = discovery.to_app_record();
        if filter::filtered_reason(&record, settings).is_some() {
            continue;
        }
        let key = format!(
            "{}\n{}",
            normalize(&record.name),
            normalize_version(&record.version)
        );
        if let Some(existing) = apps.iter_mut().find(|app| {
            format!(
                "{}\n{}",
                normalize(&app.name),
                normalize_version(&app.version)
            ) == key
        }) {
            merge(existing, record);
        } else {
            apps.push(record);
        }
    }
    apps.sort_by_key(|app| (app.filtered_reason.is_some(), app.name.to_lowercase()));
}

pub fn already_in_inventory(discovery: &DiscoveredApp, apps: &[AppRecord]) -> bool {
    let path = discovery.executable_path.replace('/', "\\").to_lowercase();
    apps.iter().any(|app| {
        app.executable_path
            .as_deref()
            .is_some_and(|candidate| candidate.replace('/', "\\").eq_ignore_ascii_case(&path))
            || (normalize(&app.name) == normalize(&discovery.name)
                && normalize_version(&app.version) == normalize_version(&discovery.version))
    })
}

fn discovery_id(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let hash = normalized.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    format!("deep-{hash:016x}")
}

fn excluded_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(windows) = std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot")) {
        roots.push(PathBuf::from(windows));
    } else {
        roots.push(PathBuf::from(r"C:\Windows"));
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(path) = std::env::var_os(variable) {
            roots.push(PathBuf::from(path));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Temp"));
    }
    roots
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    let normalize = |value: &Path| {
        value
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let path = normalize(path);
    let root = normalize(root);
    path == root
        || path
            .strip_prefix(root.as_str())
            .is_some_and(|rest| rest.starts_with('\\'))
}

fn has_excluded_component(path: &Path) -> bool {
    path.components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_lowercase();
        name == ".git" || name == "node_modules" || name.contains("cache")
    })
}

fn is_deep_helper(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    [
        "unins",
        "uninstall",
        "uninstaller",
        "updater",
        "update.exe",
        "crash",
        "werfault",
        "helper",
        "bootstrap",
        "setup",
        "installer",
        "repair",
        "elevat",
        "unitycrash",
        "unrealcef",
        "steamwebhelper",
        "gameoverlay",
        "easyanticheat",
        "battleye",
        "eosoverlay",
        "eosbootstrap",
        "redist",
        "vcredist",
        "vc_redist",
        "crashreportclient",
        "cefsubprocess",
    ]
    .iter()
    .any(|needle| name.contains(needle))
}

fn invalid_available(value: &str) -> bool {
    value.trim().is_empty()
        || value.trim() == "-"
        || value.eq_ignore_ascii_case("unknown")
        || value.eq_ignore_ascii_case("n/a")
}

fn merge(existing: &mut AppRecord, incoming: AppRecord) {
    let rank = |source: &str| match source {
        "winget" => 4,
        "scoop" | "choco" | "cargo" => 3,
        "portable" => 2,
        _ => 1,
    };
    if rank(&incoming.source) > rank(&existing.source) {
        existing.source = incoming.source;
        existing.source_detail = incoming.source_detail;
    }
    if existing.publisher.is_none() {
        existing.publisher = incoming.publisher;
    }
    if existing.install_location.is_none() {
        existing.install_location = incoming.install_location;
    }
    if existing.executable_path.is_none() {
        existing.executable_path = incoming.executable_path;
    }
    if existing.icon_path.is_none() {
        existing.icon_path = incoming.icon_path;
    }
    if existing.github_repo.is_none() {
        existing.github_repo = incoming.github_repo;
    }
    if existing.github_suggestion.is_none() {
        existing.github_suggestion = incoming.github_suggestion;
    }
    if existing.github_confidence.is_none() {
        existing.github_confidence = incoming.github_confidence;
    }
    if existing.match_hints.is_empty() {
        existing.match_hints = incoming.match_hints;
    }
    if existing.icon_data.is_none() {
        existing.icon_data = incoming.icon_data;
    }
    existing.is_prerelease |= incoming.is_prerelease;
    if existing.winget_id.is_none() {
        existing.winget_id = incoming.winget_id;
    }
    if incoming.latest_version.is_some() {
        existing.latest_version = incoming.latest_version;
    }
    if incoming.update_status == "update_available" {
        existing.update_status = incoming.update_status;
    }
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn normalize_version(value: &str) -> String {
    let value = value.trim();
    let value = if value.as_bytes().len() > 1
        && (value.as_bytes()[0] == b'v' || value.as_bytes()[0] == b'V')
        && value.as_bytes()[1].is_ascii_digit()
    {
        &value[1..]
    } else {
        value
    };
    value
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn app_id(name: &str, version: &str) -> String {
    let key = format!("{}#{}", normalize(name), version.to_lowercase());
    let hash = key.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    format!("app-{hash:016x}")
}

fn run(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success() || !o.stdout.is_empty())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

#[derive(Clone)]
struct WingetRow {
    name: String,
    id: String,
    version: String,
    available: Option<String>,
}

fn parse_winget(output: &str) -> Vec<WingetRow> {
    let lines: Vec<&str> = output.lines().collect();
    let Some(header_index) = lines.iter().position(|line| {
        let l = line.to_lowercase();
        l.contains("name") && l.contains("id") && l.contains("version")
    }) else {
        return Vec::new();
    };
    let header = lines[header_index];
    let mut columns: Vec<(usize, &str)> = ["Name", "Id", "Version", "Available", "Source"]
        .iter()
        .filter_map(|label| header.find(label).map(|pos| (pos, *label)))
        .collect();
    columns.sort_by_key(|c| c.0);
    if columns.len() < 3 {
        return Vec::new();
    }
    let start = if lines
        .get(header_index + 1)
        .map(|s| s.trim().starts_with("---"))
        .unwrap_or(false)
    {
        header_index + 2
    } else {
        header_index + 1
    };
    let mut result = Vec::new();
    for line in lines.iter().skip(start) {
        if line.trim().is_empty()
            || line.trim().starts_with("-")
            || line.contains("No installed package")
        {
            continue;
        }
        let field = |idx: usize| -> String {
            let (left, _label) = columns[idx];
            let right = columns.get(idx + 1).map(|c| c.0).unwrap_or(line.len());
            line.get(left.min(line.len())..right.min(line.len()))
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let name = field(0);
        let id = field(1);
        let version = field(2);
        if name.is_empty()
            || id.is_empty()
            || version.is_empty()
            || name.eq_ignore_ascii_case("name")
        {
            continue;
        }
        let _ = columns.iter().find(|c| c.1 == "Source");
        let available = columns
            .iter()
            .position(|c| c.1 == "Available")
            .map(field)
            .filter(|v| !v.is_empty() && v != "-");
        result.push(WingetRow {
            name,
            id,
            version,
            available,
        });
    }
    result
}

#[cfg(windows)]
fn read_uninstall_registry() -> Vec<AppRecord> {
    use winreg::{enums::*, RegKey};
    let mut apps = Vec::new();
    let roots = [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];
    for (hive, path) in roots {
        let root = RegKey::predef(hive);
        let flags = [KEY_READ | KEY_WOW64_64KEY, KEY_READ | KEY_WOW64_32KEY];
        for flag in flags {
            if let Ok(key) = root.open_subkey_with_flags(path, flag) {
                for child in key.enum_keys().flatten() {
                    if let Ok(subkey) = key.open_subkey(&child) {
                        let name: String = subkey.get_value("DisplayName").unwrap_or_default();
                        if name.trim().is_empty() {
                            continue;
                        }
                        let version: String =
                            subkey.get_value("DisplayVersion").unwrap_or_default();
                        let publisher: Option<String> = subkey.get_value("Publisher").ok();
                        let location: Option<String> = subkey
                            .get_value::<String, _>("InstallLocation")
                            .ok()
                            .filter(|s| !s.trim().is_empty());
                        let display_icon: Option<String> = subkey.get_value("DisplayIcon").ok();
                        let icon_path = display_icon.as_deref().and_then(parse_icon_path);
                        let url_info: Option<String> = subkey.get_value("URLInfoAbout").ok();
                        let help_link: Option<String> = subkey.get_value("HelpLink").ok();
                        let origin_urls: Vec<String> = [url_info.as_deref(), help_link.as_deref()]
                            .into_iter()
                            .flatten()
                            .flat_map(extract_origin_urls)
                            .chain(
                                location
                                    .as_deref()
                                    .map(Path::new)
                                    .into_iter()
                                    .flat_map(nearby_origin_urls),
                            )
                            .collect();
                        let github_repo = repo_from_origins(&origin_urls);
                        let uninstall: Option<String> = subkey.get_value("UninstallString").ok();
                        let exe = location
                            .as_deref()
                            .and_then(find_exe)
                            .or_else(|| uninstall.as_deref().and_then(exe_from_command));
                        apps.push(AppRecord {
                            name,
                            version,
                            source: "registry".into(),
                            source_detail: "Registry".into(),
                            publisher,
                            install_location: location,
                            executable_path: exe,
                            icon_path,
                            origin_urls,
                            github_repo,
                            ..Default::default()
                        });
                    }
                }
            }
        }
    }
    apps
}

#[cfg(not(windows))]
fn read_uninstall_registry() -> Vec<AppRecord> {
    Vec::new()
}

fn read_optional_managers(settings: &UserSettings) -> Vec<AppRecord> {
    let mut apps = Vec::new();
    let scoop = if source_enabled(settings, "scoop") {
        run("scoop", &["export"])
    } else {
        String::new()
    };
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&scoop) {
        let rows = value
            .get("apps")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for row in rows {
            let name = row
                .get("Name")
                .or_else(|| row.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let version = row
                .get("Version")
                .or_else(|| row.get("version"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !name.is_empty() {
                let repo = scoop_manifest_repo(name, version);
                apps.push(AppRecord {
                    name: name.into(),
                    version: version.into(),
                    source: "scoop".into(),
                    source_detail: "Scoop".into(),
                    github_repo: repo,
                    ..Default::default()
                });
            }
        }
    }
    let choco = if source_enabled(settings, "choco") {
        run("choco", &["list", "--limit-output"])
    } else {
        String::new()
    };
    for line in choco.lines() {
        if let Some((name, version)) = line.split_once('|') {
            if !name.trim().is_empty() && !name.to_lowercase().contains("packages installed") {
                apps.push(AppRecord {
                    name: name.trim().into(),
                    version: version.trim().into(),
                    source: "choco".into(),
                    source_detail: "Chocolatey".into(),
                    github_repo: choco_manifest_repo(name.trim()),
                    ..Default::default()
                });
            }
        }
    }
    let cargo = if source_enabled(settings, "cargo") {
        run("cargo", &["install", "--list"])
    } else {
        String::new()
    };
    for line in cargo.lines() {
        if let Some(header) = line.trim().strip_suffix(':') {
            if let Some((name, version)) = header.rsplit_once(" v") {
                apps.push(AppRecord {
                    name: name.into(),
                    version: version.into(),
                    source: "cargo".into(),
                    source_detail: "Cargo".into(),
                    github_repo: cargo_manifest_repo(name, version),
                    ..Default::default()
                });
            }
        }
    }
    apps
}

fn scoop_manifest_repo(name: &str, version: &str) -> Option<String> {
    let root = std::env::var_os("SCOOP")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("scoop")))?;
    let path = root
        .join("apps")
        .join(name)
        .join(version)
        .join("manifest.json");
    let text = fs::read_to_string(path).ok()?;
    extract_github_repo(&text)
}

fn choco_manifest_repo(name: &str) -> Option<String> {
    let root = std::env::var_os("ChocolateyInstall")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(r"C:\ProgramData\chocolatey")))?;
    let folder = root.join("lib").join(name);
    let files = fs::read_dir(folder).ok()?;
    for file in files.flatten().take(12) {
        if file
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("nuspec"))
        {
            if let Ok(text) = fs::read_to_string(file.path()) {
                if let Some(repo) = extract_github_repo(&text) {
                    return Some(repo);
                }
            }
        }
    }
    None
}

fn cargo_manifest_repo(name: &str, version: &str) -> Option<String> {
    let root = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)?
        .join(r".cargo\registry\src");
    for registry in fs::read_dir(root).ok()?.flatten() {
        let package = registry
            .path()
            .join(format!("{name}-{version}"))
            .join("Cargo.toml");
        if let Ok(text) = fs::read_to_string(package) {
            if let Some(repo) = extract_github_repo(&text) {
                return Some(repo);
            }
        }
    }
    None
}

fn extract_github_repo(text: &str) -> Option<String> {
    static GITHUB_URL: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let regex = GITHUB_URL.get_or_init(|| {
        regex::RegexBuilder::new(
            r"(?i)(?:https?://)?(?:www\.)?github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:\.git)?",
        )
        .build()
        .ok()
    });
    regex
        .as_ref()?
        .find_iter(text)
        .find_map(|m| crate::github::normalize_repo(m.as_str()))
}

fn extract_origin_urls(text: &str) -> Vec<String> {
    static URLS: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let regex = URLS.get_or_init(|| regex::Regex::new(r#"(?i)https?://[^\s"'<>)\]]+"#).ok());
    let Some(regex) = regex.as_ref() else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for found in regex.find_iter(text).take(16) {
        let clean = found
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '"', '\'']);
        if !urls
            .iter()
            .any(|url: &String| url.eq_ignore_ascii_case(clean))
        {
            urls.push(clean.to_string());
        }
    }
    if urls.is_empty() {
        if let Some(repo) = extract_github_repo(text) {
            urls.push(format!("https://github.com/{repo}"));
        }
    }
    urls
}

fn repo_from_origins(urls: &[String]) -> Option<String> {
    urls.iter().find_map(|url| {
        let lowered = url.to_lowercase();
        if lowered.contains("github.com/") {
            extract_github_repo(url)
        } else {
            None
        }
    })
}

fn origins_from_version_info(info: &VersionInfo) -> Vec<String> {
    [
        info.product_name.as_deref(),
        info.company_name.as_deref(),
        info.file_description.as_deref(),
        info.legal_copyright.as_deref(),
        info.comments.as_deref(),
    ]
    .into_iter()
    .flatten()
    .flat_map(extract_origin_urls)
    .collect()
}

fn repo_from_version_info(info: &VersionInfo) -> Option<String> {
    [
        info.product_name.as_deref(),
        info.company_name.as_deref(),
        info.file_description.as_deref(),
        info.legal_copyright.as_deref(),
        info.comments.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(extract_github_repo)
}

fn nearby_origin_urls(folder: &Path) -> Vec<String> {
    let mut checked = 0usize;
    let mut origins = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    if let Some(parent) = folder.parent() {
        folders.push(parent.to_path_buf());
    }
    'folders: for folder in folders {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if checked >= 24 {
                break 'folders;
            }
            let path = entry.path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !(name.starts_with("readme")
                || name.starts_with("license")
                || extension == "url"
                || extension == "json")
            {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > 1024 * 1024 {
                continue;
            }
            checked += 1;
            if let Ok(text) = fs::read_to_string(path) {
                origins.extend(extract_origin_urls(&text));
            }
        }
    }
    origins
}

fn parse_icon_path(value: &str) -> Option<String> {
    let value = value.trim().trim_matches('"');
    let value = value.split(',').next()?.trim().trim_matches('"');
    if value.is_empty() {
        None
    } else {
        Some(expand_environment(value))
    }
}

fn scan_appx(settings: &UserSettings) -> Vec<AppRecord> {
    if !source_enabled(settings, "appx") {
        return Vec::new();
    }
    let script = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new(); Get-AppxPackage | Select-Object Name,Version,Publisher,InstallLocation | ConvertTo-Json -Depth 3 -Compress";
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let json = String::from_utf8_lossy(&output.stdout)
        .trim_start_matches('\u{feff}')
        .to_string();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&json) else {
        return Vec::new();
    };
    let rows = value.as_array().cloned().unwrap_or_else(|| {
        if value.is_object() {
            vec![value]
        } else {
            Vec::new()
        }
    });
    rows.into_iter()
        .filter_map(|row| {
            let name = row.get("Name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let install_location = row
                .get("InstallLocation")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let origin_urls = install_location
                .as_deref()
                .map(appx_manifest_origins)
                .unwrap_or_default();
            let github_repo = repo_from_origins(&origin_urls);
            Some(AppRecord {
                name: name.into(),
                version: row
                    .get("Version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .into(),
                source: "appx".into(),
                source_detail: "Microsoft Store".into(),
                publisher: row
                    .get("Publisher")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                install_location,
                origin_urls,
                github_repo,
                ..Default::default()
            })
        })
        .collect()
}

fn appx_manifest_origins(install_location: &str) -> Vec<String> {
    let path = Path::new(install_location).join("AppxManifest.xml");
    fs::read_to_string(path)
        .ok()
        .map(|text| extract_origin_urls(&text))
        .unwrap_or_default()
}

fn scan_portable(settings: &UserSettings) -> Vec<AppRecord> {
    let mut apps = Vec::new();
    let mut nearby_origins: HashMap<PathBuf, Vec<String>> = HashMap::new();
    for root in &settings.scan_roots {
        let path = PathBuf::from(expand_environment(root.trim_matches('"')));
        if !path.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&path)
            .max_depth(settings.max_scan_depth.clamp(1, 10).saturating_add(1))
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy().to_lowercase();
                !(e.file_type().is_dir()
                    && (name == "node_modules"
                        || name == ".git"
                        || name == "cache"
                        || name == "caches"))
            })
            .flatten()
        {
            if !entry.file_type().is_file()
                || !entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            {
                continue;
            }
            let exe = entry.path();
            if is_helper(exe) {
                continue;
            }
            let info = version_info(exe);
            let file_stem = exe
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Unknown application");
            let parent = exe.parent().unwrap_or(&path);
            let name = info
                .product_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    parent
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(file_stem)
                        .to_string()
                });
            let version = info
                .file_version
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default();
            let location = parent.to_string_lossy().to_string();
            let origin_urls: Vec<String> = origins_from_version_info(&info)
                .into_iter()
                .chain(
                    nearby_origins
                        .entry(parent.to_path_buf())
                        .or_insert_with(|| nearby_origin_urls(parent))
                        .clone(),
                )
                .collect();
            let github_repo =
                repo_from_version_info(&info).or_else(|| repo_from_origins(&origin_urls));
            let match_hints: Vec<String> = [
                info.file_description.as_deref(),
                info.legal_copyright.as_deref(),
                info.comments.as_deref(),
                info.company_name.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(str::to_string)
            .collect();
            apps.push(AppRecord {
                name,
                version,
                source: "portable".into(),
                source_detail: "Portable".into(),
                publisher: info.company_name,
                install_location: Some(location),
                executable_path: Some(exe.to_string_lossy().to_string()),
                icon_path: Some(exe.to_string_lossy().to_string()),
                github_repo,
                origin_urls,
                match_hints,
                ..Default::default()
            });
        }
    }
    apps
}

fn expand_environment(input: &str) -> String {
    let mut expanded = String::new();
    let mut remaining = input;
    while let Some(start) = remaining.find('%') {
        expanded.push_str(&remaining[..start]);
        let after_start = &remaining[start + 1..];
        let Some(end) = after_start.find('%') else {
            expanded.push_str(&remaining[start..]);
            return expanded;
        };
        let variable = &after_start[..end];
        if variable.is_empty() {
            expanded.push('%');
        } else if let Ok(value) = std::env::var(variable) {
            expanded.push_str(&value);
        } else {
            expanded.push('%');
            expanded.push_str(variable);
            expanded.push('%');
        }
        remaining = &after_start[end + 1..];
    }
    expanded.push_str(remaining);
    expanded
}

fn is_helper(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    name.starts_with("unins")
        || [
            "updater",
            "update.exe",
            "crash",
            "helper",
            "setup",
            "installer",
            "bootstrap",
            "service",
            "repair",
            "elevat",
        ]
        .iter()
        .any(|needle| name.contains(needle))
}

fn find_exe(folder: &str) -> Option<String> {
    let path = Path::new(folder);
    if !path.is_dir() {
        return None;
    }
    std::fs::read_dir(path)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && !is_helper(p))
        .map(|p| p.to_string_lossy().to_string())
}

fn exe_from_command(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let path = if trimmed.starts_with('"') {
        trimmed.split('"').nth(1)?
    } else {
        trimmed.split_whitespace().next()?
    };
    if path.to_lowercase().ends_with(".exe") {
        Some(path.to_string())
    } else {
        None
    }
}

#[derive(Default)]
struct VersionInfo {
    product_name: Option<String>,
    company_name: Option<String>,
    file_version: Option<String>,
    file_description: Option<String>,
    legal_copyright: Option<String>,
    comments: Option<String>,
}

#[cfg(windows)]
fn version_info(path: &Path) -> VersionInfo {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};
    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(file: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
        fn VerQueryValueW(
            block: *const c_void,
            sub: *const u16,
            out: *mut *mut c_void,
            len: *mut u32,
        ) -> i32;
    }
    unsafe fn query(block: &[u8], key: &str) -> Option<String> {
        let key: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
        let mut ptr = ptr::null_mut();
        let mut len = 0;
        if VerQueryValueW(block.as_ptr().cast(), key.as_ptr(), &mut ptr, &mut len) == 0
            || ptr.is_null()
            || len == 0
        {
            return None;
        }
        let units = std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize);
        Some(
            String::from_utf16_lossy(units)
                .trim_end_matches('\0')
                .trim()
                .to_string(),
        )
        .filter(|s| !s.is_empty())
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let mut handle = 0;
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle);
        if size == 0 {
            return VersionInfo::default();
        }
        let mut block = vec![0u8; size as usize];
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, block.as_mut_ptr().cast()) == 0 {
            return VersionInfo::default();
        }
        let mut translation_ptr = ptr::null_mut();
        let mut translation_len = 0;
        let translation_key: Vec<u16> = "\\VarFileInfo\\Translation"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let (lang, codepage) = if VerQueryValueW(
            block.as_ptr().cast(),
            translation_key.as_ptr(),
            &mut translation_ptr,
            &mut translation_len,
        ) != 0
            && !translation_ptr.is_null()
            && translation_len >= 4
        {
            let vals = std::slice::from_raw_parts(translation_ptr.cast::<u16>(), 2);
            (vals[0], vals[1])
        } else {
            (0x0409u16, 0x04b0u16)
        };
        let prefix = format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\");
        VersionInfo {
            product_name: query(&block, &format!("{prefix}ProductName")),
            company_name: query(&block, &format!("{prefix}CompanyName")),
            file_version: query(&block, &format!("{prefix}FileVersion")),
            file_description: query(&block, &format!("{prefix}FileDescription")),
            legal_copyright: query(&block, &format!("{prefix}LegalCopyright")),
            comments: query(&block, &format!("{prefix}Comments")),
        }
    }
}

#[cfg(not(windows))]
fn version_info(_path: &Path) -> VersionInfo {
    VersionInfo::default()
}

#[cfg(windows)]
fn authenticode_signed(path: &Path) -> bool {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct WinTrustFileInfo {
        cb_struct: u32,
        file_path: *const u16,
        file: *mut c_void,
        known_subject: *mut Guid,
    }

    #[repr(C)]
    struct WinTrustData {
        cb_struct: u32,
        policy_callback_data: *mut c_void,
        sip_client_data: *mut c_void,
        ui_choice: u32,
        revocation_checks: u32,
        union_choice: u32,
        file_info: *mut WinTrustFileInfo,
        state_action: u32,
        state_data: *mut c_void,
        url_reference: *mut u16,
        provider_flags: u32,
        ui_context: u32,
        signature_settings: *mut c_void,
    }

    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *const Guid, data: *mut WinTrustData)
            -> i32;
    }

    let action = Guid {
        data1: 0x00aa_c56b,
        data2: 0xcd44,
        data3: 0x11d0,
        data4: [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee],
    };
    let file_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut file_info = WinTrustFileInfo {
        cb_struct: std::mem::size_of::<WinTrustFileInfo>() as u32,
        file_path: file_path.as_ptr(),
        file: ptr::null_mut(),
        known_subject: ptr::null_mut(),
    };
    let mut data = WinTrustData {
        cb_struct: std::mem::size_of::<WinTrustData>() as u32,
        policy_callback_data: ptr::null_mut(),
        sip_client_data: ptr::null_mut(),
        ui_choice: 2,
        revocation_checks: 0,
        union_choice: 1,
        file_info: &mut file_info,
        state_action: 1,
        state_data: ptr::null_mut(),
        url_reference: ptr::null_mut(),
        provider_flags: 0x0000_1000,
        ui_context: 0,
        signature_settings: ptr::null_mut(),
    };
    let result = unsafe { WinVerifyTrust(ptr::null_mut(), &action, &mut data) };
    data.state_action = 2;
    let _ = unsafe { WinVerifyTrust(ptr::null_mut(), &action, &mut data) };
    result == 0
}

#[cfg(not(windows))]
fn authenticode_signed(_path: &Path) -> bool {
    false
}
