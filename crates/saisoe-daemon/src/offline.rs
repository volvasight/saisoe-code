//! Offline GGUF models: download from Hugging Face (resumable, SHA-256
//! verified for catalog models) or register a local .gguf file, then run
//! llama.cpp's `llama-server` (Termux `llama-cpp` package, installed via
//! Settings -> Packages) on 127.0.0.1. llama-server speaks the
//! OpenAI-compatible API (`/v1/chat/completions`, `/health`), so engines
//! reach it through the same preset/proxy path as 9router.
//!
//! Honest limits: a 1.5-3B Q4 model on a 6 GB phone is slow and its
//! tool-calling is weak. It is a fallback for no-network use, not a
//! Buddy replacement.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

pub const OFFLINE_PORT: u16 = 18080;
pub const KEY_OFFLINE_ACTIVE: &str = "OFFLINE_GGUF_ACTIVE";
pub const KEY_OFFLINE_MODEL: &str = "OFFLINE_GGUF_MODEL";
pub const KEY_OFFLINE_MODE: &str = "OFFLINE_GGUF_MODE";
/// llama-server context size (`-c`), chosen in Settings -> Models.
/// Non-secret; persisted like the offline model/mode.
pub const KEY_OFFLINE_CTX: &str = "OFFLINE_GGUF_CTX";

/// Context sizes offered in Settings. 4096 was too small for real
/// engine prompts on Kyra's phone (Codex needed 8507 tokens, Claude
/// Code 14782), so the default is 16384 when RAM allows it.
pub const CONTEXT_CHOICES: &[u32] = &[4096, 8192, 16384, 32768];
pub const DEFAULT_CONTEXT: u32 = 16384;

/// Conservative KV-cache estimate per context token. Qwen2.5 1.5B/3B
/// (the catalog models) use ~28-36 KiB/token of f16 KV cache; other
/// GGUF architectures vary, so this is an estimate for the warning,
/// never a guarantee. Plus fixed compute/runtime overhead.
const KV_BYTES_PER_TOKEN: u64 = 40 * 1024;
const RUNTIME_OVERHEAD_MB: u64 = 512;

/// Estimated resident RAM (MB) for `model_size` bytes at `ctx` tokens:
/// model weights + KV cache + runtime overhead.
pub fn estimate_ram_mb(model_size: u64, ctx: u32) -> u64 {
    model_size / (1024 * 1024)
        + (u64::from(ctx) * KV_BYTES_PER_TOKEN) / (1024 * 1024)
        + RUNTIME_OVERHEAD_MB
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextOption {
    pub size: u32,
    /// Estimated RAM for the reference model (selected/downloaded).
    pub est_ram_mb: u64,
    /// Estimate fits the RAM the daemon actually sees as available
    /// (/proc/meminfo MemAvailable). False also when RAM is unknown.
    pub fits_available: bool,
}

/// Configured context from settings, if it is one of the choices.
pub fn configured_context(secrets: &std::collections::HashMap<String, String>) -> Option<u32> {
    secrets
        .get(KEY_OFFLINE_CTX)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|c| CONTEXT_CHOICES.contains(c))
}

/// Effective context: the user's choice when set, otherwise 16384
/// when the estimate fits available RAM, stepping down to the
/// largest choice that fits (4096 floor, with a warning upstream).
/// `ram_available_mb == 0` means /proc/meminfo was unreadable: RAM
/// is unknown, not guessed, so the conservative 8192 is used and
/// the UI says RAM could not be read.
pub fn effective_context(configured: Option<u32>, model_size: u64, ram_available_mb: u64) -> u32 {
    if let Some(c) = configured {
        return c;
    }
    if ram_available_mb == 0 {
        return 8192;
    }
    for &c in CONTEXT_CHOICES.iter().rev() {
        if c <= DEFAULT_CONTEXT && estimate_ram_mb(model_size, c) <= ram_available_mb {
            return c;
        }
    }
    CONTEXT_CHOICES[0]
}

/// Clear pre-start warning when the estimate exceeds the RAM the
/// daemon sees as available, or when RAM could not be read at all.
/// None when it fits.
pub fn context_warning(
    model_name: &str,
    model_size: u64,
    ctx: u32,
    ram_available_mb: u64,
) -> Option<String> {
    let est = estimate_ram_mb(model_size, ctx);
    if ram_available_mb == 0 {
        return Some(format!(
            "RAM bebas HP tidak terbaca dari /proc/meminfo, jadi konteks {ctx} untuk {model_name} (estimasi ~{est} MB) belum bisa dipastikan muat. Start tetap bisa dicoba; kalau llama-server mati sendiri, turunkan konteks atau pilih model lebih kecil."
        ));
    }
    if est > ram_available_mb {
        return Some(format!(
            "Konteks {ctx} untuk {model_name} diperkirakan butuh ~{est} MB RAM, tapi RAM bebas saat ini hanya {ram_available_mb} MB. llama-server bisa gagal start atau dimatikan Android. Turunkan konteks, pilih model lebih kecil, atau tutup aplikasi lain dulu."
        ));
    }
    None
}
/// Daemon-injected into Direct API turns only; the value itself lives in
/// `home/.saisoe/offline-api-key` (0600), never in engine/terminal env.
pub const KEY_OFFLINE_API_KEY: &str = "OFFLINE_GGUF_API_KEY";

fn api_key_path(prefix: &Path) -> PathBuf {
    prefix.join("home/.saisoe/offline-api-key")
}

/// Random per-install API key for the local llama-server and the daemon
/// proxy's offline route. Generated once (32 bytes from /dev/urandom,
/// hex), stored 0600 under the app prefix, never logged. The old static
/// key "offline" is explicitly rejected and regenerated if found.
pub fn api_key(prefix: &Path) -> Result<String, String> {
    let path = api_key_path(prefix);
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim().to_string();
        if existing.len() >= 32 && existing != "offline" {
            return Ok(existing);
        }
    }
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("read /dev/urandom: {e}"))?;
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, &key).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(key)
}

/// True only for the real per-install key; the old static "offline"
/// (or an empty/missing key) never authorizes anything.
pub fn api_key_matches(presented: &str, key: &str) -> bool {
    !key.is_empty() && key != "offline" && presented == key
}

/// Routing mode chosen in Settings -> Models:
/// `nine` (9router only), `offline` (GGUF only),
/// `combo` (9router first, offline fallback),
/// `combo_offline` (offline first, 9router fallback).
/// Both servers may run at the same time; start/stop are independent.
pub fn routing_mode(secrets: &std::collections::HashMap<String, String>) -> String {
    match secrets.get(KEY_OFFLINE_MODE).map(|v| v.as_str()) {
        Some(m @ ("nine" | "offline" | "combo" | "combo_offline")) => m.to_string(),
        _ => {
            if secrets.get(KEY_OFFLINE_ACTIVE).is_some_and(|v| v == "1") {
                "offline".into()
            } else {
                "nine".into()
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogModel {
    pub id: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub note: &'static str,
}

/// Small Q4_K_M models that fit a 6 GB phone. Sizes/hashes from the
/// Hugging Face tree API (`lfs.size` / `lfs.oid`) on 2027-01-02.
pub const CATALOG: &[CatalogModel] = &[
    CatalogModel {
        id: "qwen2.5-coder-1.5b",
        label: "Qwen2.5-Coder 1.5B Q4_K_M",
        repo: "Qwen/Qwen2.5-Coder-1.5B-Instruct-GGUF",
        file: "qwen2.5-coder-1.5b-instruct-q4_k_m.gguf",
        size: 1_117_320_768,
        sha256: "cc324af070c2ecbfd324a30884d2f951a7ff756aba85cb811a6ec436933bb046",
        note: "Coding, ringan. Rekomendasi untuk Poco 6 GB.",
    },
    CatalogModel {
        id: "qwen2.5-1.5b",
        label: "Qwen2.5 1.5B Instruct Q4_K_M",
        repo: "Qwen/Qwen2.5-1.5B-Instruct-GGUF",
        file: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        size: 1_117_320_736,
        sha256: "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e",
        note: "Umum/chat, ringan.",
    },
    CatalogModel {
        id: "qwen2.5-coder-3b",
        label: "Qwen2.5-Coder 3B Q4_K_M",
        repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF",
        file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        size: 2_104_932_800,
        sha256: "724fb256bec1ff062b2f65e4569e871ad2e95ab2a3989723d1769c54294730b7",
        note: "Coding lebih pintar, RAM mepet di 6 GB dan lebih lambat.",
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct LocalModel {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub external: bool,
    pub partial_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DownloadState {
    pub file: String,
    pub url: String,
    pub downloaded: u64,
    pub total: u64,
    pub active: bool,
    pub error: Option<String>,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflineStatus {
    pub llama_installed: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub port: u16,
    pub base_url: String,
    pub active_model: Option<String>,
    pub preset_active: bool,
    pub preset_model: String,
    pub mode: String,
    /// OpenAI-compatible endpoint, for registering manually as a
    /// provider inside the 9router dashboard (combo on the 9router side).
    pub openai_base_url: String,
    /// Per-install key for registering the endpoint in 9router manually.
    /// Shown in Settings only; never logged.
    pub api_key: String,
    pub models: Vec<LocalModel>,
    pub catalog: Vec<CatalogModel>,
    pub download: Option<DownloadState>,
    pub ram_total_mb: u64,
    pub ram_available_mb: u64,
    /// Effective context for the next start (user choice or the
    /// RAM-aware default; see effective_context).
    pub context_size: u32,
    /// Context the running llama-server was actually started with.
    pub context_running: Option<u32>,
    /// Per-choice estimate/fit for the reference model below.
    pub context_options: Vec<ContextOption>,
    /// Model the estimates were computed for (preset, else running,
    /// else first downloaded); empty when nothing is downloaded.
    pub context_model: String,
    /// Pre-start warning for the effective context, if any.
    pub context_warning: Option<String>,
    pub log_tail: Vec<String>,
}

pub struct OfflineService {
    child: Mutex<Option<tokio::process::Child>>,
    active_model: Mutex<Option<String>>,
    active_context: Mutex<Option<u32>>,
    log: Mutex<VecDeque<String>>,
    download: Mutex<Option<DownloadState>>,
    cancel: Arc<AtomicBool>,
}

impl Default for OfflineService {
    fn default() -> Self {
        Self::new()
    }
}

impl OfflineService {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
            active_model: Mutex::new(None),
            active_context: Mutex::new(None),
            log: Mutex::new(VecDeque::new()),
            download: Mutex::new(None),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
    async fn push_log(&self, line: String) {
        let mut log = self.log.lock().await;
        if log.len() >= 40 {
            log.pop_front();
        }
        log.push_back(line.chars().take(300).collect());
    }
}

pub fn models_dir(prefix: &Path) -> PathBuf {
    prefix.join("home/.saisoe/models")
}

fn registry_path(prefix: &Path) -> PathBuf {
    prefix.join("home/.saisoe/offline-models.json")
}

fn read_registry(prefix: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(registry_path(prefix)) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    Some((
                        e.get("name")?.as_str()?.to_string(),
                        e.get("path")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn write_registry(prefix: &Path, entries: &[(String, String)]) -> Result<(), String> {
    let path = registry_path(prefix);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let v: Vec<_> = entries
        .iter()
        .map(|(n, p)| serde_json::json!({"name": n, "path": p}))
        .collect();
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default())
        .map_err(|e| e.to_string())
}

pub fn is_gguf(path: &Path) -> bool {
    let mut buf = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok()
        && &buf == b"GGUF"
}

pub fn list_models(prefix: &Path) -> Vec<LocalModel> {
    let mut out = Vec::new();
    let dir = models_dir(prefix);
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".gguf") {
                let partial = std::fs::metadata(dir.join(format!("{name}.part")))
                    .map(|m| m.len())
                    .unwrap_or(0);
                out.push(LocalModel {
                    name,
                    path: path.to_string_lossy().to_string(),
                    size: entry.metadata().map(|m| m.len()).unwrap_or(0),
                    external: false,
                    partial_bytes: partial,
                });
            } else if name.ends_with(".gguf.part") {
                let base = name.trim_end_matches(".part").to_string();
                if !dir.join(&base).exists() {
                    out.push(LocalModel {
                        name: base,
                        path: dir
                            .join(name.trim_end_matches(".part"))
                            .to_string_lossy()
                            .to_string(),
                        size: 0,
                        external: false,
                        partial_bytes: entry.metadata().map(|m| m.len()).unwrap_or(0),
                    });
                }
            }
        }
    }
    for (name, path) in read_registry(prefix) {
        let p = Path::new(&path);
        if p.is_file() {
            out.push(LocalModel {
                name,
                size: std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
                path,
                external: true,
                partial_bytes: 0,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn resolve_model(prefix: &Path, name: &str) -> Option<PathBuf> {
    list_models(prefix)
        .into_iter()
        .find(|m| m.name == name && m.size > 0)
        .map(|m| PathBuf::from(m.path))
}

/// Register a GGUF already on the phone (shared storage etc.) without
/// copying gigabytes. The file stays where it is.
pub fn import_local(prefix: &Path, raw_path: &str) -> Result<LocalModel, String> {
    let path = Path::new(raw_path.trim())
        .canonicalize()
        .map_err(|_| format!("File not found: {raw_path}"))?;
    if !path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase().ends_with(".gguf"))
        .unwrap_or(false)
    {
        return Err("File must end with .gguf".into());
    }
    if !is_gguf(&path) {
        return Err("That file is not a GGUF model (bad magic header).".into());
    }
    let name = path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    if path.starts_with(models_dir(prefix)) {
        return Ok(LocalModel {
            size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
            name,
            path: path.to_string_lossy().to_string(),
            external: false,
            partial_bytes: 0,
        });
    }
    let mut entries = read_registry(prefix);
    entries.retain(|(n, _)| n != &name);
    entries.push((name.clone(), path.to_string_lossy().to_string()));
    write_registry(prefix, &entries)?;
    Ok(LocalModel {
        size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
        name,
        path: path.to_string_lossy().to_string(),
        external: true,
        partial_bytes: 0,
    })
}

pub fn delete_model(prefix: &Path, name: &str) -> Result<(), String> {
    // External registrations are only unregistered; the user's file in
    // shared storage is never deleted by us.
    let mut entries = read_registry(prefix);
    if entries.iter().any(|(n, _)| n == name) {
        entries.retain(|(n, _)| n != name);
        return write_registry(prefix, &entries);
    }
    let dir = models_dir(prefix);
    let target = dir.join(name);
    if target.parent() != Some(dir.as_path()) || !name.ends_with(".gguf") {
        return Err("Invalid model name.".into());
    }
    let _ = std::fs::remove_file(dir.join(format!("{name}.part")));
    std::fs::remove_file(&target).map_err(|e| format!("delete model: {e}"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Start (or resume) a download in the background. `url` may be a
/// Hugging Face resolve URL or any direct https .gguf link. Resume uses
/// HTTP Range on the `.part` file: 206 appends, 200 restarts cleanly.
pub async fn start_download(
    svc: &Arc<OfflineService>,
    prefix: &Path,
    url: String,
    file: String,
    expected_size: u64,
    expected_sha: Option<String>,
) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("Download URL must be https://".into());
    }
    if !file.ends_with(".gguf") || file.contains('/') || file.contains("..") {
        return Err("Invalid model file name.".into());
    }
    {
        let dl = svc.download.lock().await;
        if dl.as_ref().is_some_and(|d| d.active) {
            return Err("A model download is already running.".into());
        }
    }
    let dir = models_dir(prefix);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    svc.cancel.store(false, Ordering::SeqCst);
    *svc.download.lock().await = Some(DownloadState {
        file: file.clone(),
        url: url.clone(),
        downloaded: std::fs::metadata(dir.join(format!("{file}.part")))
            .map(|m| m.len())
            .unwrap_or(0),
        total: expected_size,
        active: true,
        error: None,
        done: false,
    });
    let svc2 = svc.clone();
    let dir2 = dir.clone();
    tokio::spawn(async move {
        let result = download_inner(&svc2, &dir2, &url, &file, expected_size, expected_sha).await;
        let mut dl = svc2.download.lock().await;
        if let Some(state) = dl.as_mut() {
            state.active = false;
            match result {
                Ok(()) => {
                    state.done = true;
                    state.error = None;
                    if state.total > 0 {
                        state.downloaded = state.total;
                    }
                }
                Err(e) => state.error = Some(e),
            }
        }
    });
    Ok(())
}

async fn download_inner(
    svc: &Arc<OfflineService>,
    dir: &Path,
    url: &str,
    file: &str,
    expected_size: u64,
    expected_sha: Option<String>,
) -> Result<(), String> {
    let part = dir.join(format!("{file}.part"));
    let final_path = dir.join(file);
    let mut offset = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if expected_size > 0 && offset > expected_size {
        let _ = std::fs::remove_file(&part);
        offset = 0;
    }
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.get(url);
    if offset > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={offset}-"));
    }
    let mut resp = req.send().await.map_err(|e| format!("download: {e}"))?;
    let status = resp.status();
    if offset > 0 && status.as_u16() == 200 {
        // Server ignored Range: restart from zero, never append a full
        // body onto a partial file.
        offset = 0;
    } else if offset > 0 && status.as_u16() != 206 {
        return Err(format!("download resume failed: HTTP {status}"));
    } else if offset == 0 && !status.is_success() {
        return Err(format!("download failed: HTTP {status}"));
    }
    let total = if expected_size > 0 {
        expected_size
    } else {
        offset + resp.content_length().unwrap_or(0)
    };
    {
        let mut dl = svc.download.lock().await;
        if let Some(state) = dl.as_mut() {
            state.total = total;
            state.downloaded = offset;
        }
    }
    let mut out = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .append(offset > 0)
        .open(&part)
        .await
        .map_err(|e| e.to_string())?;
    let mut downloaded = offset;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("download interrupted (resume will continue): {e}"))?
    {
        if svc.cancel.load(Ordering::SeqCst) {
            out.flush().await.ok();
            return Err("Download cancelled. The partial file is kept for resume.".into());
        }
        out.write_all(&chunk).await.map_err(|e| e.to_string())?;
        downloaded += chunk.len() as u64;
        let mut dl = svc.download.lock().await;
        if let Some(state) = dl.as_mut() {
            state.downloaded = downloaded;
        }
    }
    out.flush().await.map_err(|e| e.to_string())?;
    drop(out);
    if total > 0 && downloaded != total {
        return Err(format!(
            "Download incomplete: {downloaded} of {total} bytes. Tap download again to resume."
        ));
    }
    if !is_gguf(&part) {
        return Err("Downloaded file is not a GGUF model (bad magic header).".into());
    }
    if let Some(sha) = expected_sha.filter(|s| !s.is_empty()) {
        let actual = tokio::task::spawn_blocking({
            let part = part.clone();
            move || sha256_file(&part)
        })
        .await
        .map_err(|e| e.to_string())??;
        if actual != sha.to_lowercase() {
            return Err(format!(
                "SHA-256 mismatch (expected {sha}, got {actual}). Partial file kept; delete the model and download again."
            ));
        }
    }
    std::fs::rename(&part, &final_path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn cancel_download(svc: &OfflineService) {
    svc.cancel.store(true, Ordering::SeqCst);
}

/// (total, available) RAM in MB from /proc/meminfo; (0, 0) when
/// unreadable. The daemon reads the device itself; callers must
/// treat 0 as unknown, never as a guess.
pub fn ram_mb() -> (u64, u64) {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |key: &str| -> u64 {
        text.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .map(|kb| kb / 1024)
            .unwrap_or(0)
    };
    (get("MemTotal:"), get("MemAvailable:"))
}

pub async fn status(
    svc: &OfflineService,
    prefix: &Path,
    preset_active: bool,
    preset_model: String,
    mode: String,
    configured_ctx: Option<u32>,
) -> OfflineStatus {
    let (running, pid) = {
        let mut guard = svc.child.lock().await;
        let alive = matches!(guard.as_mut().map(|c| c.try_wait()), Some(Ok(None)));
        if alive {
            (true, guard.as_ref().and_then(|c| c.id()))
        } else {
            *guard = None;
            (false, None)
        }
    };
    if !running {
        *svc.active_model.lock().await = None;
        *svc.active_context.lock().await = None;
    }
    let (ram_total_mb, ram_available_mb) = ram_mb();
    let models = list_models(prefix);
    let active_model = svc.active_model.lock().await.clone();
    // Estimates are for one named reference model: the preset model
    // the engines will use, else the running one, else the first
    // downloaded. Starting a different model re-checks in start().
    let reference = [&preset_model, active_model.as_deref().unwrap_or("")]
        .into_iter()
        .find_map(|name| models.iter().find(|m| &m.name == name && m.size > 0))
        .or_else(|| models.iter().find(|m| m.size > 0));
    let (context_model, reference_size) = reference
        .map(|m| (m.name.clone(), m.size))
        .unwrap_or_default();
    let context_size = effective_context(configured_ctx, reference_size, ram_available_mb);
    let context_options = CONTEXT_CHOICES
        .iter()
        .map(|&size| {
            let est_ram_mb = estimate_ram_mb(reference_size, size);
            ContextOption {
                size,
                est_ram_mb,
                fits_available: ram_available_mb > 0 && est_ram_mb <= ram_available_mb,
            }
        })
        .collect();
    let context_warning = if context_model.is_empty() {
        None
    } else {
        context_warning(
            &context_model,
            reference_size,
            context_size,
            ram_available_mb,
        )
    };
    OfflineStatus {
        llama_installed: prefix.join("bin/llama-server").is_file(),
        running,
        pid,
        port: OFFLINE_PORT,
        base_url: format!("http://127.0.0.1:{OFFLINE_PORT}"),
        active_model,
        preset_active,
        preset_model,
        mode,
        openai_base_url: format!("http://127.0.0.1:{OFFLINE_PORT}/v1"),
        api_key: api_key(prefix).unwrap_or_default(),
        models,
        catalog: CATALOG.to_vec(),
        download: svc.download.lock().await.clone(),
        ram_total_mb,
        ram_available_mb,
        context_size,
        context_running: if running {
            *svc.active_context.lock().await
        } else {
            None
        },
        context_options,
        context_model,
        context_warning,
        log_tail: svc.log.lock().await.iter().cloned().collect(),
    }
}

/// Start llama-server for `model_name` at `ctx` tokens (None = the
/// RAM-aware default). When the estimate exceeds the RAM the daemon
/// sees as available this refuses with a clear warning unless
/// `force` is set (the UI shows the warning and asks first). A
/// server already running with a different model/context is
/// restarted so a context change actually takes effect.
pub async fn start(
    svc: &Arc<OfflineService>,
    prefix: &Path,
    model_name: &str,
    ctx: Option<u32>,
    force: bool,
) -> Result<u32, String> {
    if let Some(c) = ctx {
        if !CONTEXT_CHOICES.contains(&c) {
            return Err(format!(
                "Konteks {c} tidak dikenal. Pilihan: {}.",
                CONTEXT_CHOICES
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let model = resolve_model(prefix, model_name)
        .ok_or_else(|| format!("Model not downloaded yet: {model_name}"))?;
    let bin = prefix.join("bin/llama-server");
    if !bin.is_file() {
        return Err(
            "llama.cpp is not installed yet. Tap \"Install llama.cpp\" first (Settings -> Packages -> llama-cpp)."
                .into(),
        );
    }
    if !is_gguf(&model) {
        return Err("That file is not a GGUF model (bad magic header).".into());
    }
    let model_size = std::fs::metadata(&model).map(|m| m.len()).unwrap_or(0);
    let (_, ram_available_mb) = ram_mb();
    // A running server's own RAM comes back when it stops for a
    // restart, so add its estimate back before judging the fit;
    // otherwise every context raise would warn against itself.
    let (running_model, running_ctx) = {
        let mut guard = svc.child.lock().await;
        let alive = matches!(guard.as_mut().map(|c| c.try_wait()), Some(Ok(None)));
        if alive {
            (
                svc.active_model.lock().await.clone(),
                *svc.active_context.lock().await,
            )
        } else {
            *guard = None;
            (None, None)
        }
    };
    let freed_mb = match (&running_model, running_ctx) {
        (Some(name), Some(c)) => list_models(prefix)
            .iter()
            .find(|m| &m.name == name)
            .map(|m| estimate_ram_mb(m.size, c))
            .unwrap_or(0),
        _ => 0,
    };
    let effective_available = if ram_available_mb == 0 {
        0
    } else {
        ram_available_mb + freed_mb
    };
    let ctx = effective_context(ctx, model_size, effective_available);
    if running_model.as_deref() == Some(model_name) && running_ctx == Some(ctx) {
        return Ok(ctx);
    }
    // Warn before touching a running server: refusing here must not
    // leave the user with no server at all.
    if !force {
        if let Some(warning) = context_warning(model_name, model_size, ctx, effective_available) {
            return Err(format!(
                "{warning} Kalau tetap mau start, konfirmasi di Settings (tombol Start akan bertanya dulu)."
            ));
        }
    }
    if running_model.is_some() {
        // Different model/context: restart with the new settings.
        stop(svc).await?;
    }
    match std::net::TcpListener::bind(("127.0.0.1", OFFLINE_PORT)) {
        Ok(listener) => drop(listener),
        Err(_) => {
            return Err(format!(
                "Port {OFFLINE_PORT} is already in use by another app."
            ))
        }
    }
    let home = prefix.join("home");
    let key = api_key(prefix)?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args([
        "--host",
        "127.0.0.1",
        "--port",
        &OFFLINE_PORT.to_string(),
        "-m",
        &model.to_string_lossy(),
        "-c",
        &ctx.to_string(),
        "--parallel",
        "1",
        "--jinja",
        "--alias",
        model_name,
        "--api-key",
        &key,
    ])
    .env("HOME", &home)
    .env("PREFIX", prefix)
    .env("LD_LIBRARY_PATH", prefix.join("lib"))
    .env(
        "PATH",
        format!(
            "{}:{}",
            prefix.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        ),
    )
    .env("TMPDIR", prefix.join("tmp"))
    .envs(saisoe_box::openssl_env(prefix))
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(false);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("start llama-server: {e}"))?;
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let svc2 = svc.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    svc2.push_log(line).await;
                }
            }
        });
    }
    *svc.child.lock().await = Some(child);
    // Model load on a phone can take a while; /health answers when ready.
    let client = reqwest::Client::new();
    for _ in 0..240 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        {
            let mut guard = svc.child.lock().await;
            if let Some(child) = guard.as_mut() {
                if let Ok(Some(exit)) = child.try_wait() {
                    *guard = None;
                    let tail = svc
                        .log
                        .lock()
                        .await
                        .iter()
                        .rev()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" | ");
                    return Err(format!(
                        "llama-server exited early ({exit}). Model may be too big for RAM. {tail}"
                    ));
                }
            }
        }
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{OFFLINE_PORT}/health"))
            .bearer_auth(&key)
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await
        {
            if resp.status().is_success() {
                *svc.active_model.lock().await = Some(model_name.to_string());
                *svc.active_context.lock().await = Some(ctx);
                svc.push_log(format!(
                    "llama-server ready on 127.0.0.1:{OFFLINE_PORT} ({model_name}, konteks {ctx})"
                ))
                .await;
                return Ok(ctx);
            }
        }
    }
    Err("llama-server did not become ready within 120 seconds; check the log below.".into())
}

/// Context the running llama-server was started with, if any.
pub async fn running_context(svc: &OfflineService) -> Option<u32> {
    *svc.active_context.lock().await
}

pub async fn stop(svc: &OfflineService) -> Result<(), String> {
    let mut guard = svc.child.lock().await;
    if let Some(mut child) = guard.take() {
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    *svc.active_model.lock().await = None;
    *svc.active_context.lock().await = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_gguf(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        let mut data = b"GGUF".to_vec();
        data.extend_from_slice(&[0u8; 1024]);
        std::fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn routing_mode_defaults_and_legacy_active() {
        let mut secrets = std::collections::HashMap::new();
        assert_eq!(routing_mode(&secrets), "nine");
        secrets.insert(KEY_OFFLINE_ACTIVE.into(), "1".into());
        assert_eq!(routing_mode(&secrets), "offline");
        secrets.insert(KEY_OFFLINE_MODE.into(), "combo".into());
        assert_eq!(routing_mode(&secrets), "combo");
        secrets.insert(KEY_OFFLINE_MODE.into(), "bogus".into());
        assert_eq!(routing_mode(&secrets), "offline");
    }

    #[test]
    fn api_key_is_random_per_install_and_static_offline_rejected() {
        let dir = std::env::temp_dir().join(format!("saisoe-offline-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = api_key(&dir).unwrap();
        assert!(key.len() >= 32);
        assert_ne!(key, "offline");
        // Stable across calls (same install), different install differs.
        assert_eq!(api_key(&dir).unwrap(), key);
        let dir2 = std::env::temp_dir().join(format!("saisoe-offline-key2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        assert_ne!(api_key(&dir2).unwrap(), key);
        // The old static key never authorizes.
        assert!(!api_key_matches("offline", &key));
        assert!(!api_key_matches("", &key));
        assert!(!api_key_matches("offline", "offline"));
        assert!(api_key_matches(&key, &key));
        // A planted static key file is regenerated.
        std::fs::write(api_key_path(&dir), "offline").unwrap();
        let regenerated = api_key(&dir).unwrap();
        assert_ne!(regenerated, "offline");
        assert!(regenerated.len() >= 32);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn context_default_16384_when_ram_fits_and_steps_down_otherwise() {
        let size_1_5b = CATALOG[0].size;
        // Plenty of available RAM: the 16384 default (Claude Code's
        // ~14782-token prompt fits; 4096 did not).
        assert_eq!(effective_context(None, size_1_5b, 3000), 16384);
        // Tighter RAM steps down instead of guessing.
        assert_eq!(effective_context(None, size_1_5b, 2000), 8192);
        // Nothing fits: floor, and the warning says so clearly.
        assert_eq!(effective_context(None, size_1_5b, 1000), 4096);
        assert!(context_warning("m.gguf", size_1_5b, 4096, 1000)
            .unwrap()
            .contains("1000 MB"));
        // RAM unreadable: conservative, never a guessed 16384.
        assert_eq!(effective_context(None, size_1_5b, 0), 8192);
        assert!(context_warning("m.gguf", size_1_5b, 8192, 0)
            .unwrap()
            .contains("tidak terbaca"));
        // The user's explicit choice always wins.
        assert_eq!(effective_context(Some(32768), size_1_5b, 1000), 32768);
        assert_eq!(effective_context(Some(4096), size_1_5b, 8000), 4096);
        // Fits: no warning.
        assert!(context_warning("m.gguf", size_1_5b, 16384, 3000).is_none());
        // Estimate grows with context and model size.
        assert!(estimate_ram_mb(size_1_5b, 32768) > estimate_ram_mb(size_1_5b, 16384));
        assert!(estimate_ram_mb(CATALOG[2].size, 16384) > estimate_ram_mb(size_1_5b, 16384));
    }

    #[test]
    fn configured_context_only_accepts_offered_choices() {
        let mut secrets = std::collections::HashMap::new();
        assert_eq!(configured_context(&secrets), None);
        secrets.insert(KEY_OFFLINE_CTX.into(), "16384".into());
        assert_eq!(configured_context(&secrets), Some(16384));
        secrets.insert(KEY_OFFLINE_CTX.into(), "9999".into());
        assert_eq!(configured_context(&secrets), None);
        secrets.insert(KEY_OFFLINE_CTX.into(), "bukan-angka".into());
        assert_eq!(configured_context(&secrets), None);
    }

    #[test]
    fn catalog_models_fit_phone_and_have_hashes() {
        for m in CATALOG {
            assert!(m.size < 2_200_000_000, "{} too big", m.id);
            assert_eq!(m.sha256.len(), 64);
            assert!(m.file.ends_with(".gguf"));
        }
    }

    #[test]
    fn import_registers_external_without_copy_and_delete_only_unregisters() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("prefix");
        let shared = tmp.path().join("sdcard");
        let model = fake_gguf(&shared, "my-model.gguf");
        let imported = import_local(&prefix, model.to_str().unwrap()).unwrap();
        assert!(imported.external);
        assert_eq!(list_models(&prefix).len(), 1);
        // Non-GGUF rejected.
        let bad = shared.join("bad.gguf");
        std::fs::write(&bad, b"not a model").unwrap();
        assert!(import_local(&prefix, bad.to_str().unwrap()).is_err());
        delete_model(&prefix, "my-model.gguf").unwrap();
        assert!(list_models(&prefix).is_empty());
        assert!(model.exists(), "external file must survive unregister");
    }

    #[test]
    fn partial_download_is_listed_for_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let dir = models_dir(prefix);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.gguf.part"), vec![0u8; 500]).unwrap();
        let models = list_models(prefix);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].partial_bytes, 500);
        assert_eq!(models[0].size, 0);
    }

    #[tokio::test]
    async fn download_resumes_with_range_and_verifies_sha() {
        // Tiny local HTTP server that honours Range.
        let body: Vec<u8> = {
            let mut v = b"GGUF".to_vec();
            v.extend((0..100_000u32).map(|i| (i % 251) as u8));
            v
        };
        let sha = format!("{:x}", Sha256::digest(&body));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let body2 = body.clone();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut sock, _)) = listener.accept().await {
                let body = body2.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let offset: usize = req
                        .lines()
                        .find(|l| l.to_lowercase().starts_with("range:"))
                        .and_then(|l| l.split('=').nth(1))
                        .and_then(|v| v.trim().trim_end_matches('-').parse().ok())
                        .unwrap_or(0);
                    let slice = &body[offset..];
                    let head = if offset > 0 {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            offset,
                            body.len() - 1,
                            body.len()
                        )
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            slice.len()
                        )
                    };
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                });
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let dir = models_dir(prefix);
        std::fs::create_dir_all(&dir).unwrap();
        // Pre-seed a partial file: download must resume, not restart.
        std::fs::write(dir.join("tiny.gguf.part"), &body[..40_000]).unwrap();
        let svc = Arc::new(OfflineService::new());
        // https-only guard is for the public entry; call inner directly
        // against the local test server.
        download_inner(
            &svc,
            &dir,
            &format!("http://127.0.0.1:{port}/tiny.gguf"),
            "tiny.gguf",
            body.len() as u64,
            Some(sha),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(dir.join("tiny.gguf")).unwrap(), body);
        assert!(!dir.join("tiny.gguf.part").exists());
    }
}
