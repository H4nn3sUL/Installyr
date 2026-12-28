#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod filter;
mod github;
mod icons;
mod manifest;
mod scanner;
mod state;

use serde::Deserialize;
use serde_json::json;
use state::{InstallyrState, SharedState, UserSettings};
use std::path::PathBuf;
use tauri::{Emitter, Manager, State};

#[tauri::command]
fn get_state(state: State<'_, SharedState>) -> InstallyrState {
    state.0.lock().map(|s| s.clone()).unwrap_or_default()
}

#[tauri::command]
async fn scan_apps(
    app: tauri::AppHandle,
    full_scan: bool,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    let settings = snapshot.settings.clone();
    let _ = app.emit(
        "scan-progress",
        json!({"phase":"discovering","message":"Checking installed apps…"}),
    );

    let scan_started = std::time::Instant::now();
    let mut apps = tauri::async_runtime::spawn_blocking(move || scanner::discover(&settings))
        .await
        .map_err(|e| format!("Discovery task failed: {e}"))?;
    let discovery_ms = scan_started.elapsed().as_millis() as u64;
    snapshot.last_scan_phases.clear();
    scanner::merge_kept_discoveries(&mut apps, &snapshot.discovered_apps, &snapshot.settings);
    for app_record in &mut apps {
        if let Some(override_) = snapshot.overrides.get(&app_record.id) {
            app_record.ignored = override_.ignored;
            if let Some(repo) = &override_.github_repo {
                app_record.github_repo = Some(repo.clone());
            }
        }
    }
    github::apply_offline_matches(&mut apps, &snapshot.settings);
    filter::apply(&mut apps, &snapshot.settings);
    snapshot.apps = apps;
    snapshot.last_scan = Some(state::now_string());
    snapshot
        .last_scan_phases
        .insert("discovery_ms".into(), discovery_ms);
    snapshot
        .last_scan_phases
        .insert("icon_mode_full".into(), u64::from(full_scan));
    snapshot
        .save()
        .map_err(|e| format!("Could not save local state: {e}"))?;
    *state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())? = snapshot.clone();
    let _ = app.emit(
        "scan-progress",
        json!({"phase":"done","message":format!("Inventory ready · discovery {:.2}s · icons processing in background", discovery_ms as f64 / 1000.0)}),
    );
    schedule_icon_enrichment(app.clone(), full_scan);
    schedule_github_enrichment(app);
    Ok(snapshot)
}

#[tauri::command]
fn everything_available(state: State<'_, SharedState>) -> Result<String, String> {
    let settings = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .settings
        .clone();
    if !settings
        .enabled_sources
        .iter()
        .any(|source| source == "everything")
    {
        return Err(
            "Everything deep scanning is disabled in Settings → Sources & Everything.".into(),
        );
    }
    scanner::find_es_exe(settings.everything_cli_path.as_deref())
        .map(|path| path.to_string_lossy().to_string())
}

#[tauri::command]
async fn deep_scan_everything(
    app: tauri::AppHandle,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    let settings = snapshot.settings.clone();
    let _ = app.emit(
        "scan-progress",
        json!({"phase":"deep-scan","message":"Everything is scanning executable files…"}),
    );
    let mut discoveries =
        tauri::async_runtime::spawn_blocking(move || scanner::deep_scan_everything(&settings))
            .await
            .map_err(|e| format!("Deep scan task failed: {e}"))??;
    discoveries.retain(|discovery| !scanner::already_in_inventory(discovery, &snapshot.apps));
    let current_ids: std::collections::HashSet<_> =
        discoveries.iter().map(|item| item.id.clone()).collect();
    snapshot
        .discovered_apps
        .retain(|item| item.decision != "pending" || current_ids.contains(&item.id));
    for mut discovery in discoveries {
        if let Some(existing) = snapshot
            .discovered_apps
            .iter_mut()
            .find(|item| item.id == discovery.id)
        {
            discovery.decision = existing.decision.clone();
            *existing = discovery;
        } else {
            snapshot.discovered_apps.push(discovery);
        }
    }
    snapshot
        .discovered_apps
        .sort_by_key(|item| item.name.to_lowercase());
    scanner::merge_kept_discoveries(
        &mut snapshot.apps,
        &snapshot.discovered_apps,
        &snapshot.settings,
    );
    snapshot.last_deep_scan = Some(state::now_string());
    snapshot
        .save()
        .map_err(|e| format!("Could not save deep scan results: {e}"))?;
    *state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())? = snapshot.clone();
    schedule_icon_enrichment(app.clone(), false);
    let _ = app.emit(
        "scan-progress",
        json!({"phase":"done","message":"Deep scan results are ready to review"}),
    );
    Ok(snapshot)
}

#[tauri::command]
async fn match_remaining(
    app: tauri::AppHandle,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    let handle = app.clone();
    github::match_remaining(&mut snapshot, move |done, total, message| {
        let _ = handle.emit(
            "match-progress",
            json!({"done":done,"total":total,"message":message}),
        );
    })
    .await;
    snapshot
        .save()
        .map_err(|e| format!("Could not save GitHub matches: {e}"))?;
    *state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())? = snapshot.clone();
    let _ = app.emit(
        "match-progress",
        json!({"done":1,"total":1,"message":"GitHub matching finished"}),
    );
    Ok(snapshot)
}

#[tauri::command]
async fn github_rate_limit(
    token: Option<String>,
    state: State<'_, SharedState>,
) -> Result<github::RateLimitInfo, String> {
    let saved_token = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .settings
        .github_pat
        .clone();
    github::rate_limit(token.as_deref().or(saved_token.as_deref())).await
}

#[tauri::command]
fn clear_github_etags(state: State<'_, SharedState>) -> Result<InstallyrState, String> {
    let mut snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    snapshot.github_cache.clear();
    snapshot
        .save()
        .map_err(|e| format!("Could not clear GitHub cache: {e}"))?;
    *state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())? = snapshot.clone();
    Ok(snapshot)
}

#[tauri::command]
fn clear_icon_cache() -> Result<usize, String> {
    icons::clear_cache()
}

#[tauri::command]
async fn refresh_manifest_index(app: tauri::AppHandle) -> Result<usize, String> {
    let count = manifest::refresh().await?;
    let _ = app.emit("manifest-refreshed", json!({"count": count}));
    Ok(count)
}

#[tauri::command]
fn reset_filters(
    app: tauri::AppHandle,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut current = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?;
    let defaults = UserSettings::default();
    current.settings.extra_blacklist = defaults.extra_blacklist;
    current.settings.allowlist = defaults.allowlist;
    current.settings.driver_allowlist = defaults.driver_allowlist;
    current.settings.show_filtered = defaults.show_filtered;
    current.settings.hide_system_packages = defaults.hide_system_packages;
    current.settings.hide_hardware_drivers = defaults.hide_hardware_drivers;
    current.settings.hide_dev_runtimes = defaults.hide_dev_runtimes;
    let active_settings = current.settings.clone();
    filter::apply(&mut current.apps, &active_settings);
    current
        .save()
        .map_err(|e| format!("Could not reset filters: {e}"))?;
    let updated = current.clone();
    drop(current);
    let _ = app.emit("inventory-updated", updated.clone());
    Ok(updated)
}

#[tauri::command]
fn promote_filtered_app(
    app_id: String,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut current = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?;
    let Some(name) = current
        .apps
        .iter()
        .find(|app| app.id == app_id)
        .map(|app| app.name.clone())
    else {
        return Err("App no longer exists".into());
    };
    if !current
        .settings
        .allowlist
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&name))
    {
        current.settings.allowlist.push(name);
    }
    let active_settings = current.settings.clone();
    filter::apply(&mut current.apps, &active_settings);
    current
        .save()
        .map_err(|e| format!("Could not save allowlist: {e}"))?;
    Ok(current.clone())
}

#[tauri::command]
fn update_discovery_decision(
    id: String,
    decision: String,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    if decision != "kept" && decision != "ignored" {
        return Err("Decision must be Keep or Ignore".into());
    }
    let mut snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    let Some(discovery) = snapshot
        .discovered_apps
        .iter_mut()
        .find(|item| item.id == id)
    else {
        return Err("Discovered app no longer exists".into());
    };
    discovery.decision = decision.clone();
    if decision == "kept" {
        scanner::merge_kept_discoveries(
            &mut snapshot.apps,
            &snapshot.discovered_apps,
            &snapshot.settings,
        );
    } else {
        snapshot
            .apps
            .retain(|record| !(record.id == id && record.source_detail == "Everything deep scan"));
    }
    snapshot
        .save()
        .map_err(|e| format!("Could not save discovery choice: {e}"))?;
    *state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())? = snapshot.clone();
    Ok(snapshot)
}

#[tauri::command]
fn update_settings(
    app: tauri::AppHandle,
    settings: UserSettings,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut current = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?;
    current.settings = settings;
    let active_settings = current.settings.clone();
    filter::apply(&mut current.apps, &active_settings);
    current
        .save()
        .map_err(|e| format!("Could not save settings: {e}"))?;
    let updated = current.clone();
    drop(current);
    if updated.settings.show_icons {
        schedule_icon_enrichment(app, false);
    }
    Ok(updated)
}

#[derive(Deserialize)]
struct OverrideInput {
    app_id: String,
    github_repo: Option<String>,
    ignored: Option<bool>,
    #[serde(default)]
    rejected_repo: Option<String>,
}

#[tauri::command]
async fn update_override(
    input: OverrideInput,
    state: State<'_, SharedState>,
) -> Result<InstallyrState, String> {
    let mut snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    let repo_was_provided = input.github_repo.is_some();
    let entry = snapshot.overrides.entry(input.app_id.clone()).or_default();
    if let Some(value) = input.github_repo {
        let value = value.trim();
        entry.github_repo =
            if value.is_empty() {
                None
            } else {
                Some(github::normalize_repo(value).ok_or_else(|| {
                    "Enter a GitHub owner/repository or github.com URL".to_string()
                })?)
            };
    }
    if let Some(ignored) = input.ignored {
        entry.ignored = ignored;
    }
    let rejected_repo = input
        .rejected_repo
        .as_deref()
        .and_then(github::normalize_repo);
    if let Some(repo) = rejected_repo.as_deref() {
        if !entry
            .rejected_repos
            .iter()
            .any(|old| old.eq_ignore_ascii_case(repo))
        {
            entry.rejected_repos.push(repo.to_string());
        }
    }
    let repo_override = entry.github_repo.clone();
    let ignored_override = entry.ignored;
    let github_pat = snapshot.settings.github_pat.clone();
    if let Some(app) = snapshot.apps.iter_mut().find(|app| app.id == input.app_id) {
        if let Some(repo) = &repo_override {
            app.github_repo = Some(repo.clone());
            app.github_suggestion = None;
            app.github_confidence = None;
            app.is_prerelease = false;
            if app.source != "winget" || app.update_status != "update_available" {
                match github::latest_release_with_token(repo, github_pat.as_deref()).await {
                    Ok(latest) => {
                        app.latest_version = latest;
                        app.update_status = app
                            .latest_version
                            .as_deref()
                            .map(|value| github::compare_versions(&app.version, Some(value)))
                            .unwrap_or_else(|| "no_releases".into());
                    }
                    Err(_) => app.update_status = "unknown".into(),
                }
            }
        } else if repo_was_provided {
            app.github_repo = None;
            app.github_suggestion = None;
            app.github_confidence = None;
            app.is_prerelease = false;
            if app.source != "winget" || app.update_status != "update_available" {
                app.latest_version = None;
                app.update_status = "unknown".into();
            }
        }
        if let Some(repo) = rejected_repo.as_deref() {
            app.github_candidates
                .retain(|candidate| !candidate.repo.eq_ignore_ascii_case(repo));
            if app
                .github_suggestion
                .as_deref()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(repo))
            {
                app.github_suggestion = app
                    .github_candidates
                    .first()
                    .map(|candidate| candidate.repo.clone());
            }
            if app.github_suggestion.is_none() && app.github_repo.is_none() {
                app.update_status = "manual_check".into();
            }
        }
        app.ignored = ignored_override;
    }
    snapshot
        .save()
        .map_err(|e| format!("Could not save override: {e}"))?;
    *state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())? = snapshot.clone();
    Ok(snapshot)
}

#[tauri::command]
fn open_path(path: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err("That folder or file no longer exists".into());
    }
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_github(repo: String) -> Result<(), String> {
    let repo =
        github::normalize_repo(&repo).ok_or_else(|| "Invalid GitHub repository".to_string())?;
    let url = format!("https://github.com/{repo}");
    std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn export_snapshot(state: State<'_, SharedState>) -> Result<String, String> {
    let snapshot = state
        .0
        .lock()
        .map_err(|_| "State lock is unavailable".to_string())?
        .clone();
    snapshot.export().map_err(|e| format!("Export failed: {e}"))
}

fn main() {
    let initial = InstallyrState::load().unwrap_or_default();
    tauri::Builder::default()
        .manage(SharedState(std::sync::Mutex::new(initial)))
        .invoke_handler(tauri::generate_handler![
            get_state,
            scan_apps,
            everything_available,
            deep_scan_everything,
            update_discovery_decision,
            update_settings,
            match_remaining,
            github_rate_limit,
            clear_github_etags,
            clear_icon_cache,
            refresh_manifest_index,
            reset_filters,
            promote_filtered_app,
            update_override,
            open_path,
            open_github,
            export_snapshot
        ])
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title("Installyr");
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("failed to run Installyr");
}

fn schedule_icon_enrichment(app: tauri::AppHandle, full_scan: bool) {
    tauri::async_runtime::spawn(async move {
        let managed = app.state::<SharedState>();
        let Ok(snapshot) = managed.0.lock().map(|state| state.clone()) else {
            return;
        };
        if !snapshot.settings.show_icons {
            return;
        }
        let settings = snapshot.settings.clone();
        let mut apps = snapshot.apps.clone();
        let mut discoveries = snapshot.discovered_apps.clone();
        let expected_scan = snapshot.last_scan.clone();
        let started = std::time::Instant::now();
        let icon_app = app.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            let total = apps.len().saturating_add(discoveries.len());
            icons::enrich_apps(&mut apps, &settings, full_scan, |done, total| {
                let _ = icon_app.emit("icon-progress", json!({"done":done,"total":total}));
            });
            icons::enrich_discoveries(&mut discoveries, &settings, full_scan, |done, total| {
                let _ = icon_app.emit("icon-progress", json!({"done":done,"total":total}));
            });
            (apps, discoveries, total)
        })
        .await;
        let Ok((apps, discoveries, total)) = result else {
            return;
        };
        let Ok(mut current) = managed.0.lock() else {
            return;
        };
        if current.last_scan != expected_scan {
            return;
        }
        for app_record in &mut current.apps {
            if let Some(icon) = apps
                .iter()
                .find(|candidate| candidate.id == app_record.id)
                .and_then(|candidate| candidate.icon_data.clone())
            {
                app_record.icon_data = Some(icon);
            }
        }
        for discovery in &mut current.discovered_apps {
            if let Some(icon) = discoveries
                .iter()
                .find(|candidate| candidate.id == discovery.id)
                .and_then(|candidate| candidate.icon_data.clone())
            {
                discovery.icon_data = Some(icon);
            }
        }
        let updated = current.clone();
        drop(current);
        let _ = updated.save();
        let _ = app.emit("scan-timing", json!({"phase":"icons","elapsed_ms":started.elapsed().as_millis(),"processed":total,"mode":if full_scan {"full"} else {"fast"}}));
        let _ = app.emit("icons-ready", updated);
    });
}

fn schedule_github_enrichment(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let managed = app.state::<SharedState>();
        let Ok(mut snapshot) = managed.0.lock().map(|state| state.clone()) else {
            return;
        };
        let expected_scan = snapshot.last_scan.clone();
        let apps = snapshot.apps.clone();
        let started = std::time::Instant::now();
        let batch = snapshot.settings.github_batch_size;
        let metadata_cache = snapshot.github_cache.clone();
        let (mut apps, metadata_cache) = match tauri::async_runtime::spawn_blocking(move || {
            let mut apps = apps;
            let mut cache = metadata_cache;
            scanner::populate_winget_repo_hints(&mut apps, &mut cache, 100);
            (apps, cache)
        })
        .await
        {
            Ok(result) => result,
            Err(_) => return,
        };
        snapshot.github_cache = metadata_cache;
        github::enrich_apps(&mut apps, &mut snapshot, batch).await;
        let Ok(mut current) = managed.0.lock() else {
            return;
        };
        if current.last_scan != expected_scan {
            return;
        }
        for app_record in &mut current.apps {
            if let Some(updated) = apps.iter().find(|candidate| candidate.id == app_record.id) {
                app_record.github_repo = updated.github_repo.clone();
                app_record.github_suggestion = updated.github_suggestion.clone();
                app_record.github_confidence = updated.github_confidence;
                app_record.github_candidates = updated.github_candidates.clone();
                app_record.is_non_github = updated.is_non_github;
                app_record.latest_version = updated.latest_version.clone();
                app_record.update_status = updated.update_status.clone();
                app_record.is_prerelease = updated.is_prerelease;
            }
        }
        current.github_cache = snapshot.github_cache;
        current
            .last_scan_phases
            .insert("github_ms".into(), started.elapsed().as_millis() as u64);
        let updated = current.clone();
        let _ = updated.save();
        let _ = app.emit(
            "scan-timing",
            json!({"phase":"github","elapsed_ms":started.elapsed().as_millis()}),
        );
        let _ = app.emit("inventory-updated", updated);
    });
}
