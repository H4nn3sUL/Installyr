use crate::state::{
    now_unix, AppRecord, GithubCacheEntry, GithubCandidate, InstallyrState, UserSettings,
};
use reqwest::{header, Client, Response, StatusCode};
use serde::Deserialize;

const SEARCH_CACHE_SECONDS: u64 = 30 * 24 * 60 * 60;

#[derive(Deserialize)]
struct SeedMap {
    entries: Vec<SeedEntry>,
}
#[derive(Deserialize)]
struct SeedEntry {
    aliases: Vec<String>,
    repo: Option<String>,
    category: String,
    winget_id_hints: Vec<String>,
}

static SEED_MAP: std::sync::OnceLock<Vec<SeedEntry>> = std::sync::OnceLock::new();

pub fn apply_offline_matches(apps: &mut [AppRecord], settings: &UserSettings) {
    let seeds = SEED_MAP.get_or_init(|| {
        serde_json::from_str::<SeedMap>(include_str!("../seed_repos.json"))
            .map(|map| map.entries)
            .unwrap_or_default()
    });
    for app in apps {
        if app.github_repo.is_some() {
            continue;
        }
        if settings.seed_map_enabled {
            let app_name = normalized_app_name(&app.name);
            let winget_id = app.winget_id.as_deref().unwrap_or("");
            if let Some(seed) = seeds.iter().find(|seed| {
                seed.aliases
                    .iter()
                    .any(|alias| normalized_app_name(alias) == app_name)
                    || seed
                        .winget_id_hints
                        .iter()
                        .any(|hint| hint.eq_ignore_ascii_case(winget_id))
            }) {
                if let Some(repo) = seed.repo.as_deref().and_then(normalize_repo) {
                    app.github_repo = Some(repo);
                } else if seed.category == "commercial" || seed.category.ends_with("non-github") {
                    app.is_non_github = true;
                    app.update_status = "manual_check".into();
                }
                continue;
            }
        }
        if settings.community_manifest_enabled {
            if let Some(repo) = crate::manifest::lookup(&app.name, &app.match_hints)
                .and_then(|value| normalize_repo(&value))
            {
                app.github_repo = Some(repo);
                continue;
            }
        }
        if !app.origin_urls.is_empty()
            && app
                .origin_urls
                .iter()
                .all(|url| !url.to_lowercase().contains("github.com/"))
        {
            app.is_non_github = true;
            app.update_status = "manual_check".into();
        }
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    items: Vec<Repository>,
}

#[derive(Clone, Deserialize)]
struct Repository {
    full_name: String,
    description: Option<String>,
    #[serde(default)]
    stargazers_count: u64,
}

#[derive(Clone, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
}

#[derive(Deserialize)]
struct Tag {
    name: String,
}

#[derive(Clone, Copy)]
struct ApiIssue {
    rate_limited: bool,
    wait_seconds: u64,
}

#[derive(Deserialize)]
struct RateResponse {
    resources: RateResources,
}

#[derive(Deserialize)]
struct RateResources {
    core: RateBucket,
    search: RateBucket,
}

#[derive(Deserialize)]
struct RateBucket {
    limit: u32,
    remaining: u32,
    reset: u64,
}

#[derive(serde::Serialize)]
pub struct RateLimitInfo {
    pub core_limit: u32,
    pub core_remaining: u32,
    pub core_reset: u64,
    pub search_limit: u32,
    pub search_remaining: u32,
    pub search_reset: u64,
}

pub async fn enrich_apps(apps: &mut [AppRecord], state: &mut InstallyrState, search_batch: usize) {
    let overrides = state.overrides.clone();
    apply_overrides(apps, &overrides);
    apply_offline_matches(apps, &state.settings);
    let Ok(client) = client(state.settings.github_pat.as_deref()) else {
        return;
    };
    let mut searches = 0usize;
    let now = now_unix();
    for app in apps.iter_mut() {
        if app.ignored || app.filtered_reason.is_some() {
            continue;
        }
        let key = app.id.clone();
        let mut cached = state
            .github_cache
            .get(&key)
            .cloned()
            .or_else(|| state.github_cache.get(&app.name.to_lowercase()).cloned())
            .unwrap_or_default();
        if app.github_repo.is_none() && app.source == "winget" {
            if let Some(id) = app.winget_id.as_deref() {
                app.github_repo = state
                    .github_cache
                    .get(&format!("offline:winget:{}", id.to_lowercase()))
                    .and_then(|entry| entry.offline_repo.clone());
            }
        }
        if app.github_repo.is_none() && !app.is_non_github {
            app.github_repo = cached.repo.clone();
        }
        app.github_suggestion = cached.suggestion.clone();
        app.github_confidence = cached.confidence;
        app.github_candidates = cached.candidates.clone();
        if let Some(override_) = overrides.get(&app.id) {
            app.github_candidates.retain(|candidate| {
                !override_
                    .rejected_repos
                    .iter()
                    .any(|repo| repo.eq_ignore_ascii_case(&candidate.repo))
            });
            if app.github_suggestion.as_deref().is_some_and(|repo| {
                override_
                    .rejected_repos
                    .iter()
                    .any(|rejected| rejected.eq_ignore_ascii_case(repo))
            }) {
                app.github_suggestion = None;
            }
        }
        app.is_non_github |= cached.is_non_github;
        if app.source == "winget" && app.update_status == "update_available" {
            // WinGet already supplied the update result for this app.
        } else if let Some(repo) = app.github_repo.clone() {
            refresh_release(app, &repo, &client, &mut cached).await;
        }
        if app.github_repo.is_none() && !app.is_non_github {
            let search_fresh = now.saturating_sub(cached.search_checked_at) < SEARCH_CACHE_SECONDS;
            if !search_fresh && searches < search_batch {
                searches += 1;
                match match_repository(
                    app,
                    &client,
                    state.settings.github_confidence_threshold,
                    state
                        .settings
                        .github_pat
                        .as_deref()
                        .is_some_and(|v| !v.trim().is_empty()),
                )
                .await
                {
                    Ok(mut result) => {
                        if let Some(override_) = overrides.get(&app.id) {
                            result.candidates.retain(|candidate| {
                                !override_
                                    .rejected_repos
                                    .iter()
                                    .any(|repo| repo.eq_ignore_ascii_case(&candidate.repo))
                            });
                            if result.auto_repo.as_deref().is_some_and(|repo| {
                                override_
                                    .rejected_repos
                                    .iter()
                                    .any(|rejected| rejected.eq_ignore_ascii_case(repo))
                            }) {
                                result.auto_repo = None;
                            }
                            if result.suggestion.as_deref().is_some_and(|repo| {
                                override_
                                    .rejected_repos
                                    .iter()
                                    .any(|rejected| rejected.eq_ignore_ascii_case(repo))
                            }) {
                                result.suggestion = result
                                    .candidates
                                    .first()
                                    .map(|candidate| candidate.repo.clone());
                            }
                        }
                        cached.repo = result.auto_repo.clone();
                        cached.suggestion = result.suggestion.clone();
                        cached.confidence = result.confidence;
                        cached.candidates = result.candidates.clone();
                        cached.search_checked_at = now;
                        app.github_repo = result.auto_repo;
                        app.github_suggestion = result.suggestion;
                        app.github_confidence = result.confidence;
                        app.github_candidates = result.candidates;
                        if let Some(repo) = app.github_repo.clone() {
                            apply_release_result(
                                app,
                                &repo,
                                result.release,
                                result.release_etag,
                                &mut cached,
                            );
                        } else {
                            app.update_status = if app.github_suggestion.is_some() {
                                "suggestion"
                            } else if app.is_non_github {
                                "manual_check"
                            } else {
                                "manual_check"
                            }
                            .into();
                        }
                    }
                    Err(_) => app.update_status = "unknown".into(),
                }
            } else if app.is_non_github {
                app.update_status = "manual_check".into();
            } else if app.github_suggestion.is_some() {
                app.update_status = "suggestion".into();
            } else if cached.search_checked_at > 0 {
                app.update_status = if app.is_non_github {
                    "manual_check"
                } else {
                    "manual_check"
                }
                .into();
            } else {
                app.update_status = if app.is_non_github {
                    "manual_check"
                } else {
                    "unknown"
                }
                .into();
            }
        }
        state.github_cache.insert(key, cached);
    }
}

pub async fn match_remaining<F>(state: &mut InstallyrState, mut progress: F)
where
    F: FnMut(usize, usize, String),
{
    let overrides = state.overrides.clone();
    apply_overrides(&mut state.apps, &overrides);
    apply_offline_matches(&mut state.apps, &state.settings);
    for app in &mut state.apps {
        if app.github_repo.is_none() {
            let cached = state
                .github_cache
                .get(&app.id)
                .or_else(|| state.github_cache.get(&app.name.to_lowercase()));
            if let Some(repo) = cached.and_then(|entry| entry.repo.clone()) {
                app.github_repo = Some(repo);
            } else if app.source == "winget" {
                if let Some(id) = app.winget_id.as_deref() {
                    app.github_repo = state
                        .github_cache
                        .get(&format!("offline:winget:{}", id.to_lowercase()))
                        .and_then(|entry| entry.offline_repo.clone());
                }
            }
        }
    }
    let Ok(client) = client(state.settings.github_pat.as_deref()) else {
        progress(0, 0, "Could not create GitHub client".into());
        return;
    };
    let token = state
        .settings
        .github_pat
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let threshold = state.settings.github_confidence_threshold;
    let queued: Vec<usize> = state
        .apps
        .iter()
        .enumerate()
        .filter_map(|(index, app)| {
            (!app.ignored
                && !app.is_non_github
                && app.filtered_reason.is_none()
                && app.github_repo.is_none())
            .then_some(index)
        })
        .collect();
    let total = queued.len();
    if total == 0 {
        progress(0, 0, "No unmatched apps remain".into());
        return;
    }
    let mut completed = 0usize;
    for index in queued {
        let mut app = state.apps[index].clone();
        let key = app.id.clone();
        let mut cached = state.github_cache.get(&key).cloned().unwrap_or_default();
        let mut attempts = 0u32;
        let mut rate_wait = 10u64;
        loop {
            match match_repository(&app, &client, threshold, token.is_some()).await {
                Ok(mut result) => {
                    if let Some(override_) = overrides.get(&app.id) {
                        result.candidates.retain(|candidate| {
                            !override_
                                .rejected_repos
                                .iter()
                                .any(|repo| repo.eq_ignore_ascii_case(&candidate.repo))
                        });
                        if result.auto_repo.as_deref().is_some_and(|repo| {
                            override_
                                .rejected_repos
                                .iter()
                                .any(|rejected| rejected.eq_ignore_ascii_case(repo))
                        }) {
                            result.auto_repo = None;
                        }
                        if result.suggestion.as_deref().is_some_and(|repo| {
                            override_
                                .rejected_repos
                                .iter()
                                .any(|rejected| rejected.eq_ignore_ascii_case(repo))
                        }) {
                            result.suggestion = result
                                .candidates
                                .first()
                                .map(|candidate| candidate.repo.clone());
                        }
                    }
                    cached.repo = result.auto_repo.clone();
                    cached.suggestion = result.suggestion.clone();
                    cached.confidence = result.confidence;
                    cached.candidates = result.candidates.clone();
                    cached.search_checked_at = now_unix();
                    app.github_repo = result.auto_repo;
                    app.github_suggestion = result.suggestion;
                    app.github_confidence = result.confidence;
                    app.github_candidates = result.candidates;
                    if let Some(repo) = app.github_repo.clone() {
                        apply_release_result(
                            &mut app,
                            &repo,
                            result.release,
                            result.release_etag,
                            &mut cached,
                        );
                    } else {
                        app.update_status = if app.github_suggestion.is_some() {
                            "suggestion"
                        } else {
                            "manual_check"
                        }
                        .into();
                    }
                    break;
                }
                Err(issue) if issue.rate_limited && attempts < 4 => {
                    attempts += 1;
                    let wait = issue.wait_seconds.max(rate_wait).min(3600);
                    progress(
                        completed,
                        total,
                        format!("GitHub asked Installyr to wait {wait}s before retrying"),
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                    rate_wait = rate_wait.saturating_mul(2);
                }
                Err(_) => {
                    app.update_status = "unknown".into();
                    break;
                }
            }
        }
        state.apps[index] = app;
        state.github_cache.insert(key, cached);
        completed += 1;
        progress(
            completed,
            total,
            format!("Matched {completed} of {total} queued apps"),
        );
    }
}

fn apply_overrides(
    apps: &mut [AppRecord],
    overrides: &std::collections::HashMap<String, crate::state::ItemOverride>,
) {
    for app in apps {
        if let Some(override_) = overrides.get(&app.id) {
            app.ignored = override_.ignored;
            if let Some(repo) = &override_.github_repo {
                app.github_repo = Some(repo.clone());
            }
        }
    }
}

struct MatchResult {
    auto_repo: Option<String>,
    suggestion: Option<String>,
    confidence: Option<f32>,
    release: Option<Release>,
    release_etag: Option<String>,
    candidates: Vec<GithubCandidate>,
}

#[derive(Clone)]
struct ScoredCandidate {
    repo: String,
    score: f32,
    release: Option<Release>,
    etag: Option<String>,
}

async fn match_repository(
    app: &AppRecord,
    client: &Client,
    threshold: f32,
    authenticated: bool,
) -> Result<MatchResult, ApiIssue> {
    let name = normalized_app_name(&app.name);
    if name.is_empty() {
        return Ok(MatchResult {
            auto_repo: None,
            suggestion: None,
            confidence: None,
            release: None,
            release_etag: None,
            candidates: Vec::new(),
        });
    }
    let mut queries = vec![name.clone()];
    if let Some(publisher) = app
        .publisher
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        queries.push(format!("{} {}", normalize_search_text(publisher), name));
    }
    if queries.len() == 1 {
        if let Some(hint) = app
            .match_hints
            .iter()
            .find(|hint| !normalized_app_name(hint).is_empty())
        {
            queries.push(normalized_app_name(hint));
        }
    }
    let mut candidates: Vec<Repository> = Vec::new();
    for (query_index, query) in queries.iter().enumerate() {
        let found = search_repositories(client, &query, authenticated).await?;
        for candidate in found {
            if !candidates
                .iter()
                .any(|old| old.full_name.eq_ignore_ascii_case(&candidate.full_name))
            {
                candidates.push(candidate);
            }
        }
        let best_name_score = candidates
            .iter()
            .map(|candidate| candidate_score(app, candidate, false))
            .fold(0.0f32, f32::max);
        if best_name_score >= 0.58 || query_index + 1 == queries.len() {
            break;
        }
    }
    if candidates.is_empty() {
        return Ok(MatchResult {
            auto_repo: None,
            suggestion: None,
            confidence: None,
            release: None,
            release_etag: None,
            candidates: Vec::new(),
        });
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.stargazers_count));
    let mut scored = Vec::new();
    for candidate in candidates.into_iter().take(3) {
        let repo = normalize_repo(&candidate.full_name).unwrap_or(candidate.full_name.clone());
        let (release, etag) = fetch_release(client, &repo, None).await?;
        let release = if release.is_none() && etag.is_none() {
            fetch_latest_tag(client, &repo).await?
        } else {
            release
        };
        let has_release = release.is_some();
        let score = candidate_score(app, &candidate, has_release);
        scored.push(ScoredCandidate {
            repo,
            score,
            release,
            etag,
        });
    }
    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    let candidates = scored
        .iter()
        .take(3)
        .map(|item| GithubCandidate {
            repo: item.repo.clone(),
            confidence: item.score,
            has_releases: item.release.is_some(),
        })
        .collect::<Vec<_>>();
    let Some(best) = scored.first() else {
        return Ok(MatchResult {
            auto_repo: None,
            suggestion: None,
            confidence: None,
            release: None,
            release_etag: None,
            candidates,
        });
    };
    let score = best.score.clamp(0.0, 1.0);
    let auto_repo = (score >= threshold).then(|| best.repo.clone());
    let suggestion = (auto_repo.is_none() && score >= 0.42).then(|| best.repo.clone());
    Ok(MatchResult {
        auto_repo,
        suggestion,
        confidence: Some(score),
        release: best.release.clone(),
        release_etag: best.etag.clone(),
        candidates,
    })
}

async fn search_repositories(
    client: &Client,
    query: &str,
    authenticated: bool,
) -> Result<Vec<Repository>, ApiIssue> {
    search_pause(authenticated).await;
    let encoded = urlencoding::encode(query.trim());
    let url = format!(
        "https://api.github.com/search/repositories?q={encoded}&sort=stars&order=desc&per_page=8"
    );
    let response = client
        .get(url)
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| ApiIssue {
            rate_limited: false,
            wait_seconds: 0,
        })?;
    if response.status() == StatusCode::FORBIDDEN
        || response.status() == StatusCode::TOO_MANY_REQUESTS
    {
        return Err(rate_issue(&response));
    }
    if !response.status().is_success() {
        return Err(ApiIssue {
            rate_limited: false,
            wait_seconds: 0,
        });
    }
    response
        .json::<SearchResponse>()
        .await
        .map(|data| data.items)
        .map_err(|_| ApiIssue {
            rate_limited: false,
            wait_seconds: 0,
        })
}

async fn search_pause(authenticated: bool) {
    static LAST_SEARCH: std::sync::OnceLock<tokio::sync::Mutex<Option<tokio::time::Instant>>> =
        std::sync::OnceLock::new();
    let gate = LAST_SEARCH.get_or_init(|| tokio::sync::Mutex::new(None));
    let mut last = gate.lock().await;
    let spacing = if authenticated { 2100 } else { 6200 };
    if let Some(previous) = *last {
        let elapsed = previous.elapsed();
        let required = std::time::Duration::from_millis(spacing);
        if elapsed < required {
            tokio::time::sleep(required - elapsed).await;
        }
    }
    *last = Some(tokio::time::Instant::now());
}

fn candidate_score(app: &AppRecord, repo: &Repository, has_release: bool) -> f32 {
    let product = normalized_app_name(&app.name);
    let repo_name =
        normalized_app_name(repo.full_name.split('/').nth(1).unwrap_or(&repo.full_name));
    let product_tokens = tokens(&product);
    let repo_tokens = tokens(&repo_name);
    let overlap = product_tokens
        .iter()
        .filter(|token| repo_tokens.iter().any(|other| other == *token))
        .count();
    let union = product_tokens.len() + repo_tokens.len() - overlap;
    let jaccard = if union == 0 {
        0.0
    } else {
        overlap as f32 / union as f32
    };
    let overlap_ratio =
        overlap as f32 / product_tokens.len().max(1).min(repo_tokens.len().max(1)) as f32;
    let exact = if normalize_search_text(&product) == normalize_search_text(&repo_name) {
        1.0
    } else {
        0.0
    };
    let containment = if product.contains(&repo_name) || repo_name.contains(&product) {
        1.0
    } else {
        0.0
    };
    let desc = repo
        .description
        .as_deref()
        .map(|value| {
            let description = normalize_search_text(value);
            if !product.is_empty() && description.contains(&normalize_search_text(&product)) {
                1.0
            } else {
                token_similarity(&product_tokens, &tokens(&description))
            }
        })
        .unwrap_or(0.0);
    let owner = repo
        .full_name
        .split('/')
        .next()
        .unwrap_or("")
        .to_lowercase();
    let publisher = app
        .publisher
        .as_deref()
        .map(normalize_search_text)
        .unwrap_or_default();
    let owner_score =
        if !publisher.is_empty() && (publisher.contains(&owner) || owner.contains(&publisher)) {
            1.0
        } else {
            0.0
        };
    let stars = (repo.stargazers_count as f32 + 1.0).log10().min(6.0) / 6.0;
    let score = (0.25 * jaccard
        + 0.15 * overlap_ratio
        + 0.20 * exact
        + 0.15 * containment
        + 0.10 * desc
        + 0.06 * owner_score
        + 0.04 * stars
        + if has_release { 0.15 } else { 0.0 })
    .min(1.0);
    if !publisher.is_empty() && owner_score == 0.0 {
        (score - 0.20).max(0.0)
    } else {
        score
    }
}

fn token_similarity(left: &[String], right: &[String]) -> f32 {
    let overlap = left
        .iter()
        .filter(|token| right.iter().any(|other| other == *token))
        .count();
    overlap as f32 / left.len().max(right.len()).max(1) as f32
}

fn tokens(value: &str) -> Vec<String> {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| s.len() > 1)
        .map(|s| s.to_lowercase())
        .collect()
}

fn normalize_search_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn normalized_app_name(value: &str) -> String {
    static VERSION: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    static PAREN: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    let version = VERSION.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(v?\d+(?:\.\d+){1,}(?:[-+][a-z0-9._-]+)?)\b").ok()
    });
    let paren = PAREN.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\([^)]*(?:x64|x86|arm64|64-bit|32-bit|portable|setup|installer)[^)]*\)",
        )
        .ok()
    });
    let mut cleaned = version
        .as_ref()
        .map(|r| r.replace_all(value, " ").into_owned())
        .unwrap_or_else(|| value.into());
    cleaned = paren
        .as_ref()
        .map(|r| r.replace_all(&cleaned, " ").into_owned())
        .unwrap_or(cleaned);
    let ignored = [
        "portable",
        "setup",
        "installer",
        "x64",
        "x86",
        "arm64",
        "win64",
        "windows",
        "edition",
        "build",
        "release",
    ];
    cleaned
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| {
            !token.is_empty() && !ignored.iter().any(|word| token.eq_ignore_ascii_case(word))
        })
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

async fn refresh_release(
    app: &mut AppRecord,
    repo: &str,
    client: &Client,
    cache: &mut GithubCacheEntry,
) {
    if cache
        .repo
        .as_deref()
        .is_some_and(|cached_repo| !cached_repo.eq_ignore_ascii_case(repo))
    {
        cache.latest_version = None;
        cache.release_etag = None;
        cache.checked_at = 0;
        cache.is_prerelease = false;
    }
    if cache.checked_at > 0
        && cache.release_etag.is_none()
        && now_unix().saturating_sub(cache.checked_at) < 6 * 60 * 60
    {
        app.latest_version = cache.latest_version.clone();
        app.is_prerelease = cache.is_prerelease;
        app.update_status = if cache.is_prerelease {
            "pre_release".into()
        } else if cache.latest_version.is_some() {
            compare_versions(&app.version, cache.latest_version.as_deref())
        } else {
            "no_releases".into()
        };
        cache.repo = Some(repo.to_string());
        return;
    }
    match fetch_release(client, repo, cache.release_etag.as_deref()).await {
        Ok((Some(release), etag)) => {
            app.latest_version = Some(release.tag_name.clone());
            app.is_prerelease = release.prerelease;
            app.update_status = if release.prerelease {
                "pre_release".into()
            } else {
                compare_versions(&app.version, Some(&release.tag_name))
            };
            cache.latest_version = Some(release.tag_name);
            cache.is_prerelease = release.prerelease;
            cache.release_etag = etag.or_else(|| cache.release_etag.clone());
            cache.checked_at = now_unix();
        }
        Ok((None, etag)) => {
            if cache.latest_version.is_some() && etag.is_some() {
                app.latest_version = cache.latest_version.clone();
                app.is_prerelease = cache.is_prerelease;
                app.update_status = if cache.is_prerelease {
                    "pre_release".into()
                } else {
                    compare_versions(&app.version, cache.latest_version.as_deref())
                };
            } else {
                match fetch_latest_tag(client, repo).await {
                    Ok(Some(tag)) => {
                        app.latest_version = Some(tag.tag_name.clone());
                        app.is_prerelease = false;
                        app.update_status = compare_versions(&app.version, Some(&tag.tag_name));
                        cache.latest_version = Some(tag.tag_name);
                        cache.is_prerelease = false;
                    }
                    _ => {
                        app.latest_version = None;
                        app.is_prerelease = false;
                        app.update_status = "no_releases".into();
                        cache.latest_version = None;
                    }
                }
            }
            cache.release_etag = etag.or_else(|| cache.release_etag.clone());
            cache.checked_at = now_unix();
        }
        Err(_) => {
            app.latest_version = cache.latest_version.clone();
            app.is_prerelease = cache.is_prerelease;
            app.update_status = if cache.is_prerelease {
                "pre_release".into()
            } else {
                compare_versions(&app.version, cache.latest_version.as_deref())
            };
        }
    }
    cache.repo = Some(repo.to_string());
}

fn apply_release_result(
    app: &mut AppRecord,
    repo: &str,
    release: Option<Release>,
    etag: Option<String>,
    cache: &mut GithubCacheEntry,
) {
    if cache
        .repo
        .as_deref()
        .is_some_and(|cached_repo| !cached_repo.eq_ignore_ascii_case(repo))
    {
        cache.latest_version = None;
        cache.release_etag = None;
        cache.checked_at = 0;
        cache.is_prerelease = false;
    }
    if let Some(release) = release {
        app.latest_version = Some(release.tag_name.clone());
        app.is_prerelease = release.prerelease;
        app.update_status = if release.prerelease {
            "pre_release".into()
        } else {
            compare_versions(&app.version, Some(&release.tag_name))
        };
        cache.latest_version = Some(release.tag_name);
        cache.is_prerelease = release.prerelease;
    } else {
        app.latest_version = None;
        app.is_prerelease = false;
        app.update_status = "no_releases".into();
        cache.latest_version = None;
        cache.is_prerelease = false;
    }
    cache.release_etag = etag;
    cache.checked_at = now_unix();
    cache.repo = Some(repo.to_string());
}

async fn fetch_release(
    client: &Client,
    repo: &str,
    etag: Option<&str>,
) -> Result<(Option<Release>, Option<String>), ApiIssue> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut request = client
        .get(url)
        .header(header::ACCEPT, "application/vnd.github+json");
    if let Some(etag) = etag.filter(|s| !s.is_empty()) {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    let response = request.send().await.map_err(|_| ApiIssue {
        rate_limited: false,
        wait_seconds: 0,
    })?;
    if response.status() == StatusCode::NOT_MODIFIED {
        let response_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        return Ok((None, response_etag.or_else(|| etag.map(str::to_string))));
    }
    if response.status() == StatusCode::NOT_FOUND {
        return Ok((None, None));
    }
    if response.status() == StatusCode::FORBIDDEN
        || response.status() == StatusCode::TOO_MANY_REQUESTS
    {
        return Err(rate_issue(&response));
    }
    if !response.status().is_success() {
        return Err(ApiIssue {
            rate_limited: false,
            wait_seconds: 0,
        });
    }
    let response_etag = response
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let release = response.json::<Release>().await.map_err(|_| ApiIssue {
        rate_limited: false,
        wait_seconds: 0,
    })?;
    Ok((Some(release), response_etag))
}

async fn fetch_latest_tag(client: &Client, repo: &str) -> Result<Option<Release>, ApiIssue> {
    let response = client
        .get(format!(
            "https://api.github.com/repos/{repo}/tags?per_page=1"
        ))
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| ApiIssue {
            rate_limited: false,
            wait_seconds: 0,
        })?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if response.status() == StatusCode::FORBIDDEN
        || response.status() == StatusCode::TOO_MANY_REQUESTS
    {
        return Err(rate_issue(&response));
    }
    if !response.status().is_success() {
        return Err(ApiIssue {
            rate_limited: false,
            wait_seconds: 0,
        });
    }
    let tags = response.json::<Vec<Tag>>().await.map_err(|_| ApiIssue {
        rate_limited: false,
        wait_seconds: 0,
    })?;
    Ok(tags.into_iter().next().map(|tag| Release {
        tag_name: tag.name,
        prerelease: false,
    }))
}

fn rate_issue(response: &Response) -> ApiIssue {
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let reset = response
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let wait = retry
        .or_else(|| reset.map(|value| value.saturating_sub(now_unix())))
        .unwrap_or(10);
    ApiIssue {
        rate_limited: true,
        wait_seconds: wait,
    }
}

fn client(token: Option<&str>) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent("Installyr/0.2 (local Windows recovery inventory)")
        .timeout(std::time::Duration::from_secs(12));
    if let Some(token) = token.map(str::trim).filter(|s| !s.is_empty()) {
        let value = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "GitHub token contains invalid characters".to_string())?;
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, value);
        headers.insert(
            "x-github-api-version",
            header::HeaderValue::from_static("2022-11-28"),
        );
        builder = builder.default_headers(headers);
    }
    builder.build().map_err(|e| e.to_string())
}

pub async fn rate_limit(token: Option<&str>) -> Result<RateLimitInfo, String> {
    let client = client(token)?;
    let response = client
        .get("https://api.github.com/rate_limit")
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("GitHub returned {}", response.status()));
    }
    let limits = response
        .json::<RateResponse>()
        .await
        .map_err(|e| e.to_string())?
        .resources;
    Ok(RateLimitInfo {
        core_limit: limits.core.limit,
        core_remaining: limits.core.remaining,
        core_reset: limits.core.reset,
        search_limit: limits.search.limit,
        search_remaining: limits.search.remaining,
        search_reset: limits.search.reset,
    })
}

pub async fn latest_release_with_token(
    repo: &str,
    token: Option<&str>,
) -> Result<Option<String>, String> {
    let repo = normalize_repo(repo).ok_or_else(|| "Invalid repository".to_string())?;
    let client = client(token)?;
    match fetch_release(&client, &repo, None).await {
        Ok((Some(release), _)) => Ok(Some(release.tag_name)),
        Ok((None, _)) => fetch_latest_tag(&client, &repo)
            .await
            .map(|tag| tag.map(|value| value.tag_name))
            .map_err(|_| "GitHub tag lookup failed or was rate limited".to_string()),
        Err(_) => Err("GitHub release lookup failed or was rate limited".to_string()),
    }
}

pub fn compare_versions(local: &str, remote: Option<&str>) -> String {
    let Some(remote) = remote else {
        return "unknown".into();
    };
    let Some(local_parts) = numeric_version(local) else {
        return if local.trim().eq_ignore_ascii_case(remote.trim()) {
            "up_to_date".into()
        } else {
            "unknown".into()
        };
    };
    let Some(remote_parts) = numeric_version(remote) else {
        return if local.trim().eq_ignore_ascii_case(remote.trim()) {
            "up_to_date".into()
        } else {
            "unknown".into()
        };
    };
    for index in 0..local_parts.len().max(remote_parts.len()) {
        let left = *local_parts.get(index).unwrap_or(&0);
        let right = *remote_parts.get(index).unwrap_or(&0);
        if right > left {
            return "update_available".into();
        }
        if right < left {
            return "up_to_date".into();
        }
    }
    "up_to_date".into()
}

fn numeric_version(value: &str) -> Option<Vec<u64>> {
    let value = value.trim().trim_start_matches(|c| c == 'v' || c == 'V');
    let start = value.find(|c: char| c.is_ascii_digit())?;
    let numeric: String = value[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let parts: Vec<_> = numeric
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<_, _>>()
        .ok()?;
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

pub fn normalize_repo(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_end_matches('/');
    let path = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("github.com/"))
        .or_else(|| trimmed.strip_prefix("www.github.com/"))
        .unwrap_or(trimmed);
    let path = path
        .split(|c| c == '?' || c == '#')
        .next()
        .unwrap_or(path)
        .trim_matches('/');
    let mut pieces = path.split('/');
    let owner = pieces.next()?;
    let repo = pieces.next()?.trim_end_matches(".git");
    if owner.is_empty()
        || repo.is_empty()
        || !owner.chars().all(valid_repo_char)
        || !repo.chars().all(valid_repo_char)
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn valid_repo_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
}
