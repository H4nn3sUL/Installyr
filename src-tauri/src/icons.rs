use crate::state::{AppRecord, DiscoveredApp, UserSettings};
use serde::Serialize;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

const WORKERS: usize = 4;
const PER_BINARY_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Serialize)]
struct IconTask {
    id: String,
    paths: Vec<String>,
    cache_path: String,
}

struct IconResult {
    id: String,
    data_uri: Option<String>,
}

pub fn enrich_apps<F>(
    apps: &mut [AppRecord],
    settings: &UserSettings,
    extract_missing: bool,
    mut progress: F,
) where
    F: FnMut(usize, usize),
{
    if !settings.show_icons {
        return;
    }
    let root = icon_root();
    let mut tasks = Vec::new();
    for app in apps.iter_mut() {
        let paths = valid_paths(
            [app.icon_path.as_deref(), app.executable_path.as_deref()]
                .into_iter()
                .flatten(),
        );
        let Some(key) = icon_key(&paths) else {
            continue;
        };
        let cache_path = root.join(format!("{key}.png"));
        match fs::read(&cache_path) {
            Ok(bytes) if is_png(&bytes) => app.icon_data = Some(data_uri(&bytes)),
            _ if extract_missing => tasks.push(IconTask {
                id: app.id.clone(),
                paths,
                cache_path: cache_path.to_string_lossy().to_string(),
            }),
            _ => app.icon_data = None,
        }
    }
    let total = tasks.len();
    run_tasks(&mut tasks, apps, total, &mut progress, &root);
}

pub fn enrich_discoveries<F>(
    items: &mut [DiscoveredApp],
    settings: &UserSettings,
    extract_missing: bool,
    mut progress: F,
) where
    F: FnMut(usize, usize),
{
    if !settings.show_icons {
        return;
    }
    let root = icon_root();
    let mut tasks = Vec::new();
    for item in items.iter_mut() {
        let paths = valid_paths([Some(item.executable_path.as_str())].into_iter().flatten());
        let Some(key) = icon_key(&paths) else {
            continue;
        };
        let cache_path = root.join(format!("{key}.png"));
        match fs::read(&cache_path) {
            Ok(bytes) if is_png(&bytes) => item.icon_data = Some(data_uri(&bytes)),
            _ if extract_missing => tasks.push(IconTask {
                id: item.id.clone(),
                paths,
                cache_path: cache_path.to_string_lossy().to_string(),
            }),
            _ => item.icon_data = None,
        }
    }
    let total = tasks.len();
    run_tasks_discovered(&mut tasks, items, total, &mut progress, &root);
}

pub fn clear_cache() -> Result<usize, String> {
    let root = icon_root();
    if !root.exists() {
        return Ok(0);
    }
    let count = fs::read_dir(&root)
        .map_err(|error| error.to_string())?
        .flatten()
        .filter(|entry| entry.path().is_file())
        .count();
    fs::remove_dir_all(&root).map_err(|error| error.to_string())?;
    fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    Ok(count)
}

fn run_tasks<F>(
    tasks: &mut Vec<IconTask>,
    apps: &mut [AppRecord],
    total: usize,
    progress: &mut F,
    root: &Path,
) where
    F: FnMut(usize, usize),
{
    let results = process_tasks(tasks, root, progress, total);
    for result in results {
        if let Some(app) = apps.iter_mut().find(|app| app.id == result.id) {
            app.icon_data = result.data_uri;
        }
    }
}

fn run_tasks_discovered<F>(
    tasks: &mut Vec<IconTask>,
    items: &mut [DiscoveredApp],
    total: usize,
    progress: &mut F,
    root: &Path,
) where
    F: FnMut(usize, usize),
{
    let results = process_tasks(tasks, root, progress, total);
    for result in results {
        if let Some(item) = items.iter_mut().find(|item| item.id == result.id) {
            item.icon_data = result.data_uri;
        }
    }
}

fn process_tasks<F>(
    tasks: &mut Vec<IconTask>,
    root: &Path,
    progress: &mut F,
    total: usize,
) -> Vec<IconResult>
where
    F: FnMut(usize, usize),
{
    if tasks.is_empty() || fs::create_dir_all(root).is_err() {
        return Vec::new();
    }
    let tasks = Arc::new(std::mem::take(tasks));
    let next = Arc::new(AtomicUsize::new(0));
    let (sender, receiver) = mpsc::channel::<IconResult>();
    let mut workers = Vec::new();
    for _ in 0..WORKERS.min(tasks.len()) {
        let tasks = Arc::clone(&tasks);
        let next = Arc::clone(&next);
        let sender = sender.clone();
        workers.push(thread::spawn(move || loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(task) = tasks.get(index) else {
                break;
            };
            let data_uri = if extract_one(task) {
                fs::read(&task.cache_path)
                    .ok()
                    .filter(|bytes| is_png(bytes))
                    .map(|bytes| data_uri(&bytes))
            } else {
                None
            };
            if sender
                .send(IconResult {
                    id: task.id.clone(),
                    data_uri,
                })
                .is_err()
            {
                break;
            }
        }));
    }
    drop(sender);
    let mut results = Vec::with_capacity(tasks.len());
    for completed in 1..=tasks.len() {
        let Ok(result) = receiver.recv() else {
            break;
        };
        results.push(result);
        progress(completed, total);
    }
    for worker in workers {
        let _ = worker.join();
    }
    results
}

fn valid_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for path in paths {
        let path = PathBuf::from(path);
        if path.is_file() {
            let value = path.to_string_lossy().to_string();
            if !result
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&value))
            {
                result.push(value);
            }
        }
    }
    result
}

fn icon_key(paths: &[String]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let mut hash = 0xcbf29ce484222325u64;
    for path in paths {
        let metadata = fs::metadata(path).ok()?;
        let modified = metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let value = format!(
            "{}|{}|{}|{}",
            path.to_lowercase(),
            modified.as_secs(),
            modified.subsec_nanos(),
            metadata.len()
        );
        for byte in value.bytes() {
            hash = (hash ^ byte as u64).wrapping_mul(0x100000001b3);
        }
    }
    Some(format!("{hash:016x}"))
}

fn extract_one(task: &IconTask) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let Ok(payload) = serde_json::to_vec(task) else {
        return false;
    };
    let script = r#"$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.Drawing; $item=[Console]::In.ReadToEnd() | ConvertFrom-Json; $icon=$null; foreach($candidate in $item.paths) { if($null -ne $icon){break}; try { if([IO.Path]::GetExtension($candidate) -ieq '.ico'){$icon=[Drawing.Icon]::new($candidate)}else{$icon=[Drawing.Icon]::ExtractAssociatedIcon($candidate)} } catch {} }; if($null -eq $icon){exit 2}; try { $source=$icon.ToBitmap(); $bitmap=[Drawing.Bitmap]::new($source,32,32); $bitmap.Save($item.cache_path,[Drawing.Imaging.ImageFormat]::Png); $bitmap.Dispose(); $source.Dispose(); $icon.Dispose() } catch { exit 3 }"#;
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(&payload).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
    }
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < PER_BINARY_TIMEOUT => {
                thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

fn icon_root() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(dirs::data_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("Installyr")
        .join("icons")
}

fn data_uri(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let block = (a << 16) | (b << 8) | c;
        encoded.push(TABLE[((block >> 18) & 63) as usize] as char);
        encoded.push(TABLE[((block >> 12) & 63) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            TABLE[((block >> 6) & 63) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            TABLE[(block & 63) as usize] as char
        } else {
            '='
        });
    }
    format!("data:image/png;base64,{encoded}")
}
