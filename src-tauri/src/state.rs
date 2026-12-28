use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize)]
struct SnapshotExport {
    schema_version: u32,
    generated_at: String,
    winget: Vec<SnapshotApp>,
    github_portable: Vec<SnapshotApp>,
    other_installers: Vec<SnapshotApp>,
}

#[derive(Serialize)]
struct SnapshotApp {
    name: String,
    version: String,
    source: String,
    source_detail: String,
    publisher: Option<String>,
    winget_id: Option<String>,
    github_repo: Option<String>,
    install_location: Option<String>,
    latest_version: Option<String>,
    update_status: String,
}

impl From<&AppRecord> for SnapshotApp {
    fn from(app: &AppRecord) -> Self {
        Self {
            name: app.name.clone(),
            version: app.version.clone(),
            source: app.source.clone(),
            source_detail: app.source_detail.clone(),
            publisher: app.publisher.clone(),
            winget_id: app.winget_id.clone(),
            github_repo: app.github_repo.clone(),
            install_location: app.install_location.clone(),
            latest_version: app.latest_version.clone(),
            update_status: app.update_status.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    pub scan_roots: Vec<String>,
    pub extra_blacklist: Vec<String>,
    pub allowlist: Vec<String>,
    pub driver_allowlist: Vec<String>,
    pub show_filtered: bool,
    pub hide_system_packages: bool,
    pub hide_hardware_drivers: bool,
    pub hide_dev_runtimes: bool,
    pub github_pat: Option<String>,
    pub github_batch_size: usize,
    pub github_confidence_threshold: f32,
    pub seed_map_enabled: bool,
    pub community_manifest_enabled: bool,
    pub enabled_sources: Vec<String>,
    pub max_scan_depth: usize,
    pub everything_cli_path: Option<String>,
    pub include_appx: bool,
    pub row_density: String,
    pub show_icons: bool,
    pub export_folder: Option<String>,
    pub export_json: bool,
    pub export_markdown: bool,
    pub export_csv: bool,
}

impl Default for UserSettings {
    fn default() -> Self {
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        let mut roots = vec![r"C:\Tools".to_string()];
        for suffix in ["Apps", "Desktop", "Downloads"] {
            if !profile.is_empty() {
                roots.push(format!("{profile}\\{suffix}"));
            }
        }
        Self {
            scan_roots: roots,
            extra_blacklist: Vec::new(),
            allowlist: vec![
                "visual studio code".into(),
                "microsoft powertoys".into(),
                "OpenTabletDriver".into(),
            ],
            driver_allowlist: vec!["OpenTabletDriver".into()],
            show_filtered: false,
            hide_system_packages: true,
            hide_hardware_drivers: true,
            hide_dev_runtimes: true,
            github_pat: None,
            github_batch_size: 15,
            github_confidence_threshold: 0.78,
            seed_map_enabled: true,
            community_manifest_enabled: false,
            enabled_sources: vec![
                "winget".into(),
                "registry".into(),
                "portable".into(),
                "scoop".into(),
                "choco".into(),
                "cargo".into(),
                "everything".into(),
            ],
            max_scan_depth: 3,
            everything_cli_path: None,
            include_appx: false,
            row_density: "compact".into(),
            show_icons: true,
            export_folder: None,
            export_json: true,
            export_markdown: true,
            export_csv: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemOverride {
    pub github_repo: Option<String>,
    pub ignored: bool,
    pub rejected_repos: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubCandidate {
    pub repo: String,
    pub confidence: f32,
    pub has_releases: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub source: String,
    pub source_detail: String,
    pub publisher: Option<String>,
    pub install_location: Option<String>,
    pub executable_path: Option<String>,
    pub winget_id: Option<String>,
    pub github_repo: Option<String>,
    pub github_suggestion: Option<String>,
    pub github_confidence: Option<f32>,
    pub github_candidates: Vec<GithubCandidate>,
    pub is_non_github: bool,
    pub is_prerelease: bool,
    pub match_hints: Vec<String>,
    pub origin_urls: Vec<String>,
    pub latest_version: Option<String>,
    pub update_status: String,
    pub ignored: bool,
    pub filtered_reason: Option<String>,
    pub icon_data: Option<String>,
    pub icon_path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoveredApp {
    pub id: String,
    pub name: String,
    pub version: String,
    pub publisher: Option<String>,
    pub install_location: Option<String>,
    pub executable_path: String,
    pub file_size: u64,
    pub decision: String,
    pub icon_data: Option<String>,
    pub github_repo: Option<String>,
    pub github_suggestion: Option<String>,
    pub github_confidence: Option<f32>,
    pub match_hints: Vec<String>,
    pub origin_urls: Vec<String>,
}

impl Default for DiscoveredApp {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            version: String::new(),
            publisher: None,
            install_location: None,
            executable_path: String::new(),
            file_size: 0,
            decision: "pending".into(),
            icon_data: None,
            github_repo: None,
            github_suggestion: None,
            github_confidence: None,
            match_hints: Vec::new(),
            origin_urls: Vec::new(),
        }
    }
}

impl DiscoveredApp {
    pub fn to_app_record(&self) -> AppRecord {
        AppRecord {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            source: "portable".into(),
            source_detail: "Everything deep scan".into(),
            publisher: self.publisher.clone(),
            install_location: self.install_location.clone(),
            executable_path: Some(self.executable_path.clone()),
            icon_data: self.icon_data.clone(),
            icon_path: Some(self.executable_path.clone()),
            github_repo: self.github_repo.clone(),
            github_suggestion: self.github_suggestion.clone(),
            github_confidence: self.github_confidence,
            match_hints: self.match_hints.clone(),
            origin_urls: self.origin_urls.clone(),
            ..Default::default()
        }
    }
}

impl Default for AppRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            version: String::new(),
            source: "other".into(),
            source_detail: String::new(),
            publisher: None,
            install_location: None,
            executable_path: None,
            winget_id: None,
            github_repo: None,
            github_suggestion: None,
            github_confidence: None,
            github_candidates: Vec::new(),
            is_non_github: false,
            is_prerelease: false,
            match_hints: Vec::new(),
            origin_urls: Vec::new(),
            latest_version: None,
            update_status: "unknown".into(),
            ignored: false,
            filtered_reason: None,
            icon_data: None,
            icon_path: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubCacheEntry {
    pub repo: Option<String>,
    pub latest_version: Option<String>,
    pub checked_at: u64,
    pub search_checked_at: u64,
    pub release_etag: Option<String>,
    pub suggestion: Option<String>,
    pub confidence: Option<f32>,
    pub candidates: Vec<GithubCandidate>,
    pub is_non_github: bool,
    pub is_prerelease: bool,
    pub offline_repo: Option<String>,
    pub offline_checked_at: u64,
}

impl Default for GithubCacheEntry {
    fn default() -> Self {
        Self {
            repo: None,
            latest_version: None,
            checked_at: 0,
            search_checked_at: 0,
            release_etag: None,
            suggestion: None,
            confidence: None,
            candidates: Vec::new(),
            is_non_github: false,
            is_prerelease: false,
            offline_repo: None,
            offline_checked_at: 0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallyrState {
    pub schema_version: u32,
    pub settings: UserSettings,
    pub overrides: HashMap<String, ItemOverride>,
    pub github_cache: HashMap<String, GithubCacheEntry>,
    pub apps: Vec<AppRecord>,
    pub discovered_apps: Vec<DiscoveredApp>,
    pub last_scan: Option<String>,
    #[serde(default)]
    pub last_scan_phases: HashMap<String, u64>,
    pub last_deep_scan: Option<String>,
}

impl Default for InstallyrState {
    fn default() -> Self {
        Self {
            schema_version: 1,
            settings: UserSettings::default(),
            overrides: HashMap::new(),
            github_cache: HashMap::new(),
            apps: Vec::new(),
            discovered_apps: Vec::new(),
            last_scan: None,
            last_scan_phases: HashMap::new(),
            last_deep_scan: None,
        }
    }
}

pub struct SharedState(pub Mutex<InstallyrState>);

impl InstallyrState {
    pub fn path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(dirs::data_dir)
            .unwrap_or_else(std::env::temp_dir);
        base.join("Installyr").join("installyr-state.json")
    }

    fn legacy_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(dirs::data_dir)
            .unwrap_or_else(std::env::temp_dir);
        base.join("AppVault").join("appvault-state.json")
    }

    pub fn load() -> io::Result<Self> {
        let path = Self::path();
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::read(Self::legacy_path()) {
                    Ok(bytes) => serde_json::from_slice(&bytes)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
                    Err(legacy_error) if legacy_error.kind() == io::ErrorKind::NotFound => {
                        Ok(Self::default())
                    }
                    Err(legacy_error) => Err(legacy_error),
                }
            }
            Err(error) => Err(error),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path();
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Invalid state path"))?;
        fs::create_dir_all(parent)?;
        let temp = parent.join("installyr-state.json.tmp");
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        fs::write(&temp, bytes)?;
        if path.exists() {
            fs::remove_file(&path)?;
        }
        fs::rename(temp, path)
    }

    pub fn export(&self) -> io::Result<String> {
        let configured_base = self
            .settings
            .export_folder
            .as_deref()
            .map(expand_environment)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let base = configured_base
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    std::env::var_os("USERPROFILE")
                        .map(PathBuf::from)
                        .unwrap_or_else(std::env::temp_dir)
                        .join(path)
                }
            })
            .unwrap_or_else(|| {
                let mut path = dirs::document_dir().unwrap_or_else(|| {
                    std::env::var_os("USERPROFILE")
                        .map(PathBuf::from)
                        .unwrap_or_else(std::env::temp_dir)
                });
                path.push("Installyr");
                path
            });
        fs::create_dir_all(&base)?;
        let apps: Vec<_> = self
            .apps
            .iter()
            .filter(|a| !a.ignored && a.filtered_reason.is_none())
            .collect();
        let json_path = base.join("installyr-backup.json");
        let md_path = base.join("installyr-backup.md");
        let winget: Vec<_> = apps
            .iter()
            .filter(|a| a.source == "winget")
            .map(|app| SnapshotApp::from(*app))
            .collect();
        let github_portable: Vec<_> = apps
            .iter()
            .filter(|a| a.source == "portable" || a.github_repo.is_some())
            .map(|app| SnapshotApp::from(*app))
            .collect();
        let other_installers: Vec<_> = apps
            .iter()
            .filter(|a| a.source != "winget" && a.source != "portable" && a.github_repo.is_none())
            .map(|app| SnapshotApp::from(*app))
            .collect();
        let export = SnapshotExport {
            schema_version: 1,
            generated_at: now_string(),
            winget,
            github_portable,
            other_installers,
        };
        if self.settings.export_json {
            fs::write(
                &json_path,
                serde_json::to_vec_pretty(&export).map_err(io::Error::other)?,
            )?;
        }

        let mut markdown = String::from("# Installyr recovery snapshot\n\n");
        markdown.push_str(&format!("Generated: {}\n\n", now_string()));
        for (title, group) in [
            ("WinGet", &export.winget),
            ("GitHub / Portable", &export.github_portable),
            ("Other Installers", &export.other_installers),
        ] {
            markdown.push_str(&format!("## {title}\n\n"));
            let mut matching: Vec<_> = group.iter().collect();
            matching.sort_by_key(|a| a.name.to_lowercase());
            if matching.is_empty() {
                markdown.push_str("_None detected._\n\n");
            }
            for app in matching {
                let name = app.name.replace('[', "\\[").replace(']', "\\]");
                let mut line = format!("- **{name}** — {}", app.version);
                if let Some(id) = &app.winget_id {
                    line.push_str(&format!(" (`winget install {id}`)"));
                }
                if let Some(repo) = &app.github_repo {
                    line.push_str(&format!(" — https://github.com/{repo}"));
                }
                if let Some(path) = &app.install_location {
                    line.push_str(&format!(" — `{path}`"));
                }
                markdown.push_str(&line);
                markdown.push('\n');
            }
            markdown.push('\n');
        }
        if self.settings.export_markdown {
            fs::write(&md_path, markdown)?;
        }
        if self.settings.export_csv {
            let mut csv = String::from("App Name,Source,Installed Version,Latest Version,WinGet ID,GitHub Repository,Install Location,Status\n");
            for app in &apps {
                let values = [
                    app.name.as_str(),
                    app.source_detail.as_str(),
                    app.version.as_str(),
                    app.latest_version.as_deref().unwrap_or(""),
                    app.winget_id.as_deref().unwrap_or(""),
                    app.github_repo.as_deref().unwrap_or(""),
                    app.install_location.as_deref().unwrap_or(""),
                    app.update_status.as_str(),
                ];
                csv.push_str(
                    &values
                        .iter()
                        .map(|value| csv_escape(value))
                        .collect::<Vec<_>>()
                        .join(","),
                );
                csv.push('\n');
            }
            fs::write(base.join("installyr-backup.csv"), csv)?;
        }
        Ok(base.to_string_lossy().to_string())
    }
}

fn csv_escape(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn expand_environment(input: &str) -> String {
    let mut expanded = String::new();
    let mut remaining = input;
    while let Some(start) = remaining.find('%') {
        expanded.push_str(&remaining[..start]);
        let tail = &remaining[start + 1..];
        let Some(end) = tail.find('%') else {
            expanded.push_str(&remaining[start..]);
            return expanded;
        };
        let name = &tail[..end];
        expanded.push_str(&std::env::var(name).unwrap_or_else(|_| format!("%{name}%")));
        remaining = &tail[end + 1..];
    }
    expanded.push_str(remaining);
    expanded
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn now_string() -> String {
    let seconds = now_unix();
    let days = (seconds / 86_400) as i64;
    let day_seconds = seconds % 86_400;
    let shifted = days + 719_468;
    let era = (if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    }) / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        day_seconds / 3_600,
        (day_seconds % 3_600) / 60,
        day_seconds % 60
    )
}
