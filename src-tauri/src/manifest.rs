use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

const COMMUNITY_INDEX_URL: &str =
    "https://raw.githubusercontent.com/0PandaDEV/awesome-windows/main/README.md";
const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CommunityEntry {
    pub aliases: Vec<String>,
    pub repo: String,
    pub category: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct CommunityIndex {
    source: String,
    refreshed_at: String,
    entries: Vec<CommunityEntry>,
}

pub fn lookup(name: &str, hints: &[String]) -> Option<String> {
    let index = read_index().ok()?;
    let keys = std::iter::once(name)
        .chain(hints.iter().map(String::as_str))
        .map(normalize)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    index
        .entries
        .into_iter()
        .find(|entry| {
            entry
                .aliases
                .iter()
                .any(|alias| keys.iter().any(|key| normalize(alias) == *key))
        })
        .map(|entry| entry.repo)
}

pub async fn refresh() -> Result<usize, String> {
    let client = reqwest::Client::builder()
        .user_agent("Installyr/0.3 (local app inventory)")
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(COMMUNITY_INDEX_URL)
        .send()
        .await
        .map_err(|e| format!("Could not download community index: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("Community index returned {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_INDEX_BYTES as u64)
    {
        return Err("Community index is larger than 8 MB".into());
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_INDEX_BYTES {
        return Err("Community index is larger than 8 MB".into());
    }
    let text = String::from_utf8_lossy(&bytes);
    let entries = parse_markdown(&text);
    if entries.is_empty() {
        return Err("No GitHub repository entries were found in the index".into());
    }
    let index = CommunityIndex {
        source: COMMUNITY_INDEX_URL.into(),
        refreshed_at: crate::state::now_string(),
        entries,
    };
    let path = cache_path();
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid cache path".to_string())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    fs::write(
        path,
        serde_json::to_vec_pretty(&index).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(index.entries.len())
}

fn read_index() -> Result<CommunityIndex, String> {
    let bytes = fs::read(cache_path()).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

fn parse_markdown(text: &str) -> Vec<CommunityEntry> {
    let Ok(link) = Regex::new(
        r"\[([^\]]{2,100})\]\(https?://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)(?:\.git)?(?:[/#?][^)]*)?\)",
    ) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for captures in link.captures_iter(text) {
        let Some(alias) = captures.get(1).map(|m| m.as_str().trim()) else {
            continue;
        };
        let Some(repo) = captures.get(2).map(|m| m.as_str().trim_end_matches(".git")) else {
            continue;
        };
        if alias.starts_with("http")
            || alias.starts_with('!')
            || alias.eq_ignore_ascii_case("source")
        {
            continue;
        }
        if entries
            .iter()
            .any(|entry: &CommunityEntry| entry.repo.eq_ignore_ascii_case(repo))
        {
            continue;
        }
        entries.push(CommunityEntry {
            aliases: vec![
                alias.to_string(),
                repo.split('/').nth(1).unwrap_or(repo).replace('-', " "),
            ],
            repo: repo.into(),
            category: "community".into(),
        });
    }
    entries
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn cache_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(dirs::data_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("Installyr")
        .join("cache")
        .join("community-manifest-index.json")
}
