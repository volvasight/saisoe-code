use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tar::{Archive, EntryType};
use tokio::io::AsyncWriteExt;

pub const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CURRENT_VERSION_CODE: u64 = 50;
pub const DEFAULT_OTA_FEED_URL: &str = "volvasight/saisoe-code";

pub const SETTING_OTA_FEED_URL: &str = "ota_feed_url";
pub const SETTING_OTA_AUTO_CHECK: &str = "ota_auto_check";

pub fn default_feed_url() -> String {
    std::env::var("SAISOE_OTA_FEED_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_OTA_FEED_URL.to_string())
}

const MAX_WEB_BUNDLE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_APK_BYTES: u64 = 160 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtaAppArtifact {
    pub version: String,
    #[serde(default)]
    pub version_code: Option<u64>,
    pub apk_url: String,
    pub apk_sha256: String,
    #[serde(default)]
    pub apk_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtaWebArtifact {
    pub version: String,
    pub bundle_url: String,
    pub bundle_sha256: String,
    #[serde(default)]
    pub bundle_size: Option<u64>,
    #[serde(default)]
    pub min_app_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtaManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub app: Option<OtaAppArtifact>,
    #[serde(default)]
    pub web: Option<OtaWebArtifact>,
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebOtaMeta {
    pub web_version: String,
    pub base_app_version: String,
    pub sha256: String,
    pub applied_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadedApkInfo {
    pub file_name: String,
    pub version: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtaCheckResult {
    pub checked_at: String,
    pub feed_url: String,
    pub resolved_feed_url: String,
    pub app_version: String,
    pub version_code: u64,
    pub web_version: String,
    pub web_update_available: bool,
    pub app_update_available: bool,
    pub web_requires_app_update: bool,
    pub notes: String,
    pub published_at: Option<String>,
    pub manifest: OtaManifest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtaStatusSnapshot {
    pub app_version: String,
    pub version_code: u64,
    pub web_version: String,
    pub web_is_ota: bool,
    pub web_has_backup: bool,
    pub feed_url: String,
    pub resolved_feed_url: String,
    pub auto_check: bool,
    pub last_check: Option<OtaCheckResult>,
    pub last_error: Option<String>,
    pub downloaded_apk: Option<DownloadedApkInfo>,
}

fn parse_semver_parts(raw: &str) -> [u64; 3] {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix('v').or_else(|| s.strip_prefix('V')) {
        s = rest;
    }
    if let Some((head, _)) = s.split_once('-') {
        s = head;
    }
    if let Some((head, _)) = s.split_once('+') {
        s = head;
    }
    let mut out = [0u64; 3];
    for (idx, part) in s.split('.').take(3).enumerate() {
        out[idx] = part.trim().parse::<u64>().unwrap_or(0);
    }
    out
}

pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let pa = parse_semver_parts(a);
    let pb = parse_semver_parts(b);
    pa.cmp(&pb)
}

fn is_valid_gh_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && seg != "."
        && seg != ".."
}

pub fn resolve_feed_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Update feed URL is empty");
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let lower = trimmed.to_ascii_lowercase();
        let rest = if lower.starts_with("https://github.com/") {
            Some(&trimmed["https://github.com/".len()..])
        } else if lower.starts_with("http://github.com/") {
            Some(&trimmed["http://github.com/".len()..])
        } else {
            None
        };
        if let Some(path) = rest {
            let clean = path
                .split(['?', '#'])
                .next()
                .unwrap_or(path)
                .trim_matches('/');
            let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() == 2 && is_valid_gh_segment(segs[0]) && is_valid_gh_segment(segs[1]) {
                let repo = segs[1].strip_suffix(".git").unwrap_or(segs[1]);
                return Ok(format!(
                    "https://github.com/{}/{}/releases/latest/download/manifest.json",
                    segs[0], repo
                ));
            }
        }
        return Ok(trimmed.to_string());
    }
    if !trimmed.contains("://") {
        let clean = trimmed.trim_matches('/');
        let segs: Vec<&str> = clean.split('/').collect();
        if segs.len() == 2 && is_valid_gh_segment(segs[0]) && is_valid_gh_segment(segs[1]) {
            let repo = segs[1].strip_suffix(".git").unwrap_or(segs[1]);
            return Ok(format!(
                "https://github.com/{}/{}/releases/latest/download/manifest.json",
                segs[0], repo
            ));
        }
    }
    bail!("Enter owner/repo or a full https://.../manifest.json URL")
}

pub fn resolve_asset_url(manifest_url: &str, asset_url: &str) -> Result<String> {
    let trimmed = asset_url.trim();
    if trimmed.is_empty() {
        bail!("Asset URL is empty");
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }
    let base = reqwest::Url::parse(manifest_url)
        .with_context(|| format!("invalid manifest URL: {manifest_url}"))?;
    let joined = base
        .join(trimmed)
        .with_context(|| format!("invalid relative asset URL: {trimmed}"))?;
    if joined.scheme() != "http" && joined.scheme() != "https" {
        bail!("unsupported asset URL scheme: {}", joined.scheme());
    }
    Ok(joined.to_string())
}

pub fn web_backup_dir(web_dir: &Path) -> PathBuf {
    let name = web_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("web");
    web_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{name}.backup"))
}

fn web_staging_dir(web_dir: &Path) -> PathBuf {
    let name = web_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("web");
    web_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{name}.staging"))
}

pub fn read_web_ota_meta(web_dir: &Path) -> Option<WebOtaMeta> {
    let content = fs::read_to_string(web_dir.join(".ota_meta")).ok()?;
    let mut web_version = None;
    let mut base_app_version = None;
    let mut sha256 = None;
    let mut applied_at = None;
    for line in content.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim().to_string();
            match k.trim() {
                "web_version" => web_version = Some(val),
                "base_app_version" => base_app_version = Some(val),
                "sha256" => sha256 = Some(val),
                "applied_at" => applied_at = Some(val),
                _ => {}
            }
        }
    }
    Some(WebOtaMeta {
        web_version: web_version.filter(|s| !s.is_empty())?,
        base_app_version: base_app_version.unwrap_or_else(|| CURRENT_APP_VERSION.to_string()),
        sha256: sha256.unwrap_or_default(),
        applied_at: applied_at.unwrap_or_default(),
    })
}

pub fn write_web_ota_meta(web_dir: &Path, meta: &WebOtaMeta) -> Result<()> {
    let text = format!(
        "web_version={}\nbase_app_version={}\nsha256={}\napplied_at={}\n",
        meta.web_version.trim(),
        meta.base_app_version.trim(),
        meta.sha256.trim().to_ascii_lowercase(),
        meta.applied_at.trim()
    );
    fs::write(web_dir.join(".ota_meta"), text)?;
    Ok(())
}

pub fn current_web_version(web_dir: &Path) -> (String, bool) {
    if web_dir.join("index.html").exists() {
        if let Some(meta) = read_web_ota_meta(web_dir) {
            // A leftover .ota_meta from an older APK must never make the
            // bundled Web UI look older than the app itself: that turned a
            // stale manifest into a downgrade "update" prompt. Only a Web
            // OTA bundle strictly newer than the installed app counts.
            if compare_semver(&meta.web_version, CURRENT_APP_VERSION) == Ordering::Greater {
                return (meta.web_version, true);
            }
        }
    }
    (CURRENT_APP_VERSION.to_string(), false)
}

/// Decide update flags for a manifest against the installed app/web.
/// Never offer a version that is not strictly newer than what is installed:
/// a stale/cached manifest (older or equal) yields no prompt at all.
pub fn evaluate_manifest(
    manifest: &OtaManifest,
    installed_app_version: &str,
    installed_version_code: u64,
    installed_web_version: &str,
) -> (bool, bool, bool) {
    let app_update_available = manifest
        .app
        .as_ref()
        .map(
            |app| match compare_semver(&app.version, installed_app_version) {
                Ordering::Greater => true,
                // Same version name only counts when the build number is also
                // newer than the installed build; equal/older never prompts.
                Ordering::Equal => app
                    .version_code
                    .map(|code| code > installed_version_code)
                    .unwrap_or(false),
                Ordering::Less => false,
            },
        )
        .unwrap_or(false);

    let mut web_update_available = false;
    let mut web_requires_app_update = false;
    if let Some(web) = manifest.web.as_ref() {
        // The Web UI bundled with the installed APK is the floor: a web
        // bundle at or below the installed app version is a downgrade,
        // even if a stale .ota_meta claims an older web version.
        let floor =
            if compare_semver(installed_web_version, installed_app_version) == Ordering::Greater {
                installed_web_version
            } else {
                installed_app_version
            };
        if compare_semver(&web.version, floor) == Ordering::Greater {
            let min_ok = web
                .min_app_version
                .as_deref()
                .map(|min| compare_semver(installed_app_version, min) != Ordering::Less)
                .unwrap_or(true);
            if min_ok {
                web_update_available = true;
            } else {
                web_requires_app_update = true;
            }
        }
    }
    (
        web_update_available,
        app_update_available,
        web_requires_app_update,
    )
}

/// Re-derive the flags of a cached check result against the currently
/// installed app, so state recorded before an APK update (or from a stale
/// manifest) can never resurrect an already-installed update prompt.
pub fn sanitize_check_result(check: &mut OtaCheckResult, installed_web_version: &str) {
    let (web, app, requires) = evaluate_manifest(
        &check.manifest,
        CURRENT_APP_VERSION,
        CURRENT_VERSION_CODE,
        installed_web_version,
    );
    check.web_update_available = web;
    check.app_update_available = app;
    check.web_requires_app_update = requires;
    check.app_version = CURRENT_APP_VERSION.to_string();
    check.version_code = CURRENT_VERSION_CODE;
    check.web_version = installed_web_version.to_string();
}

fn http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!("SaIsoECode/{CURRENT_APP_VERSION}"))
        .build()
        .context("failed to build HTTP client")
}

fn normalize_sha256(raw: &str) -> Result<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.len() != 64 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("Invalid or missing SHA-256 checksum in manifest");
    }
    Ok(s)
}

pub async fn check_for_updates(feed_input: &str, web_dir: &Path) -> Result<OtaCheckResult> {
    let resolved_feed_url = resolve_feed_url(feed_input)?;
    let client = http_client(15)?;
    let resp = client
        .get(&resolved_feed_url)
        // Always refetch: a CDN-cached "latest" manifest must not keep
        // offering the previous release after a newer one is installed.
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .header(reqwest::header::PRAGMA, "no-cache")
        .send()
        .await
        .with_context(|| format!("failed to fetch manifest from {resolved_feed_url}"))?;
    if !resp.status().is_success() {
        bail!(
            "Manifest request failed with HTTP {}",
            resp.status().as_u16()
        );
    }
    let manifest: OtaManifest = resp
        .json()
        .await
        .context("invalid JSON in update manifest")?;

    let (web_version, _) = current_web_version(web_dir);
    let (web_update_available, app_update_available, web_requires_app_update) = evaluate_manifest(
        &manifest,
        CURRENT_APP_VERSION,
        CURRENT_VERSION_CODE,
        &web_version,
    );

    Ok(OtaCheckResult {
        checked_at: Utc::now().to_rfc3339(),
        feed_url: feed_input.trim().to_string(),
        resolved_feed_url,
        app_version: CURRENT_APP_VERSION.to_string(),
        version_code: CURRENT_VERSION_CODE,
        web_version,
        web_update_available,
        app_update_available,
        web_requires_app_update,
        notes: manifest.notes.clone().unwrap_or_default(),
        published_at: manifest.published_at.clone(),
        manifest,
    })
}

fn sanitize_archive_rel_path(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => clean.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("Unsafe path in web bundle archive: {}", path.display());
            }
        }
    }
    Ok(clean)
}

fn extract_web_tar_gz_safe(gz_bytes: &[u8], out_dir: &Path) -> Result<()> {
    if out_dir.exists() {
        fs::remove_dir_all(out_dir)?;
    }
    fs::create_dir_all(out_dir)?;

    let decoder = GzDecoder::new(gz_bytes);
    let mut archive = Archive::new(decoder);

    for entry in archive.entries().context("failed reading tar.gz entries")? {
        let mut entry = entry.context("corrupt tar.gz entry")?;
        let etype = entry.header().entry_type();
        if matches!(
            etype,
            EntryType::Symlink
                | EntryType::Link
                | EntryType::Char
                | EntryType::Block
                | EntryType::Fifo
        ) {
            bail!("Refusing special/link entry in web bundle archive");
        }
        let raw_path = entry
            .path()
            .context("invalid path in archive")?
            .to_path_buf();
        let rel = sanitize_archive_rel_path(&raw_path)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let dest = out_dir.join(&rel);
        if etype == EntryType::Directory {
            fs::create_dir_all(&dest)?;
        } else if etype == EntryType::Regular || etype == EntryType::Continuous {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            entry.unpack(&dest)?;
        }
    }

    // Flatten a single top-level directory (e.g. dist/ or web/) if index.html is nested inside it.
    if !out_dir.join("index.html").exists() {
        let kids: Vec<PathBuf> = fs::read_dir(out_dir)?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .collect();
        if kids.len() == 1 && kids[0].is_dir() && kids[0].join("index.html").exists() {
            let nested = &kids[0];
            for item in fs::read_dir(nested)? {
                let item = item?;
                let target = out_dir.join(item.file_name());
                fs::rename(item.path(), target)?;
            }
            fs::remove_dir_all(nested)?;
        }
    }

    let index = out_dir.join("index.html");
    let meta = fs::metadata(&index).context("web bundle missing index.html")?;
    if meta.len() == 0 {
        bail!("web bundle index.html is empty");
    }
    Ok(())
}

pub async fn apply_web_bundle<F>(
    manifest_url: &str,
    artifact: &OtaWebArtifact,
    web_dir: &Path,
    pkg_id: &str,
    mut on_progress: F,
) -> Result<WebOtaMeta>
where
    F: FnMut(&str, u8, String) + Send,
{
    let expected_sha = normalize_sha256(&artifact.bundle_sha256)?;
    let url = resolve_asset_url(manifest_url, &artifact.bundle_url)?;

    on_progress(
        "downloading",
        5,
        format!("Downloading Web UI v{}…", artifact.version),
    );
    let client = http_client(120)?;
    let resp = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("failed to download web bundle from {url}"))?;
    if !resp.status().is_success() {
        bail!(
            "Web bundle download failed with HTTP {}",
            resp.status().as_u16()
        );
    }

    let total = resp.content_length().or(artifact.bundle_size).unwrap_or(0);
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 5;
    let mut bytes = Vec::new();
    let mut hasher = Sha256::new();
    let mut stream = resp.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("error while reading web bundle stream")?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_WEB_BUNDLE_BYTES {
            bail!(
                "Web bundle exceeds max allowed size ({} MB)",
                MAX_WEB_BUNDLE_BYTES / (1024 * 1024)
            );
        }
        hasher.update(&chunk);
        bytes.extend_from_slice(&chunk);
        if total > 0 {
            let pct = ((downloaded.saturating_mul(75)) / total).min(75) as u8 + 5;
            if pct >= last_pct.saturating_add(5) {
                last_pct = pct;
                on_progress("downloading", pct, format!("Downloading Web UI… {pct}%"));
            }
        }
    }

    on_progress("verifying", 84, "Verifying SHA-256 checksum…".into());
    let actual_sha = hex::encode(hasher.finalize());
    if actual_sha != expected_sha {
        bail!(
            "Web bundle checksum mismatch (expected {}, got {})",
            &expected_sha[..12],
            &actual_sha[..12]
        );
    }

    on_progress("extracting", 92, "Installing Web UI bundle…".into());
    let staging = web_staging_dir(web_dir);
    let backup = web_backup_dir(web_dir);
    extract_web_tar_gz_safe(&bytes, &staging)?;

    let meta = WebOtaMeta {
        web_version: artifact.version.trim().to_string(),
        base_app_version: CURRENT_APP_VERSION.to_string(),
        sha256: actual_sha,
        applied_at: Utc::now().to_rfc3339(),
    };
    write_web_ota_meta(&staging, &meta)?;
    let mut stamp = fs::File::create(staging.join(".version"))?;
    writeln!(stamp, "{CURRENT_APP_VERSION}-{pkg_id}")?;

    // Atomic swap with rollback safety if rename fails.
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
    let had_existing = web_dir.exists();
    if had_existing {
        fs::rename(web_dir, &backup).context("failed to back up existing web directory")?;
    }
    if let Err(e) = fs::rename(&staging, web_dir) {
        if had_existing && backup.exists() {
            let _ = fs::rename(&backup, web_dir);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(anyhow!("failed to activate staged web bundle: {e}"));
    }

    on_progress(
        "done",
        100,
        format!("Web UI updated to v{}", meta.web_version),
    );
    Ok(meta)
}

pub fn rollback_web_bundle(web_dir: &Path) -> Result<String> {
    let backup = web_backup_dir(web_dir);
    if !backup.join("index.html").exists() {
        bail!("No Web UI backup available to roll back");
    }
    let tmp_old = web_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("web.rollback_tmp");
    if tmp_old.exists() {
        let _ = fs::remove_dir_all(&tmp_old);
    }
    let had_current = web_dir.exists();
    if had_current {
        fs::rename(web_dir, &tmp_old).context("failed to stage current web dir for rollback")?;
    }
    if let Err(e) = fs::rename(&backup, web_dir) {
        if had_current && tmp_old.exists() {
            let _ = fs::rename(&tmp_old, web_dir);
        }
        return Err(anyhow!("failed to restore backup web dir: {e}"));
    }
    if tmp_old.exists() {
        let _ = fs::remove_dir_all(&tmp_old);
    }
    let (ver, _) = current_web_version(web_dir);
    Ok(ver)
}

fn sanitize_version_for_file(version: &str) -> String {
    let clean: String = version
        .trim()
        .trim_start_matches(['v', 'V'])
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if clean.is_empty() {
        "latest".to_string()
    } else {
        clean
    }
}

pub async fn download_apk<F>(
    manifest_url: &str,
    artifact: &OtaAppArtifact,
    data_dir: &Path,
    mut on_progress: F,
) -> Result<DownloadedApkInfo>
where
    F: FnMut(&str, u8, String) + Send,
{
    let expected_sha = normalize_sha256(&artifact.apk_sha256)?;
    let url = resolve_asset_url(manifest_url, &artifact.apk_url)?;
    let updates_dir = data_dir.join("updates");
    fs::create_dir_all(&updates_dir)?;

    let safe_ver = sanitize_version_for_file(&artifact.version);
    let file_name = format!("SaIsoECode-v{safe_ver}-arm64.apk");
    let part_path = updates_dir.join(format!("{file_name}.part"));
    let final_path = updates_dir.join(&file_name);

    let _ = fs::remove_file(&part_path);
    on_progress(
        "downloading",
        2,
        format!("Downloading SaIsoE Code v{}…", artifact.version),
    );

    let client = http_client(300)?;
    let resp = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("failed to download APK from {url}"))?;
    if !resp.status().is_success() {
        bail!("APK download failed with HTTP {}", resp.status().as_u16());
    }

    let total = resp.content_length().or(artifact.apk_size).unwrap_or(0);
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 2;
    let mut hasher = Sha256::new();
    let mut file = tokio::fs::File::create(&part_path).await?;
    let mut stream = resp.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(anyhow!("error while downloading APK: {e}"));
            }
        };
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_APK_BYTES {
            let _ = tokio::fs::remove_file(&part_path).await;
            bail!(
                "APK exceeds max allowed size ({} MB)",
                MAX_APK_BYTES / (1024 * 1024)
            );
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        if total > 0 {
            let pct = ((downloaded.saturating_mul(90)) / total).min(90) as u8 + 2;
            if pct >= last_pct.saturating_add(5) {
                last_pct = pct;
                on_progress("downloading", pct, format!("Downloading APK… {pct}%"));
            }
        }
    }
    file.flush().await?;
    drop(file);

    on_progress("verifying", 95, "Verifying APK SHA-256 checksum…".into());
    let actual_sha = hex::encode(hasher.finalize());
    if actual_sha != expected_sha {
        let _ = fs::remove_file(&part_path);
        bail!(
            "APK checksum mismatch (expected {}, got {})",
            &expected_sha[..12],
            &actual_sha[..12]
        );
    }

    // Remove older cached APKs once the new APK is verified.
    if let Ok(entries) = fs::read_dir(&updates_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p != part_path && p.extension().and_then(|e| e.to_str()) == Some("apk") {
                let _ = fs::remove_file(p);
            }
        }
    }
    fs::rename(&part_path, &final_path).context("failed to finalize downloaded APK")?;

    on_progress(
        "ready",
        100,
        format!("SaIsoE Code v{} ready to install", artifact.version),
    );
    Ok(DownloadedApkInfo {
        file_name,
        version: artifact.version.trim().to_string(),
        sha256: actual_sha,
        size_bytes: downloaded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tar::{Builder, Header};

    #[test]
    fn versions_match_the_android_app() {
        let manifest = include_str!("../../../android/AndroidManifest.xml");
        let installer =
            include_str!("../../../android/src/id/volvasight/saisoecode/RuntimeInstaller.java");
        assert!(manifest.contains(&format!("android:versionCode=\"{CURRENT_VERSION_CODE}\"")));
        assert!(manifest.contains(&format!("android:versionName=\"{CURRENT_APP_VERSION}\"")));
        assert!(installer.contains(&format!("STAMP_VERSION = \"{CURRENT_APP_VERSION}\"")));
    }

    #[test]
    fn compares_semver_strings() {
        assert_eq!(compare_semver("0.9.1", "0.9.0"), Ordering::Greater);
        assert_eq!(compare_semver("v1.0.0", "0.99.9"), Ordering::Greater);
        assert_eq!(compare_semver("0.9.0", "v0.9.0"), Ordering::Equal);
        assert_eq!(compare_semver("0.8.9", "0.9.0"), Ordering::Less);
        assert_eq!(compare_semver("0.9.1-rc1", "0.9.0"), Ordering::Greater);
    }

    fn manifest_for(version: &str, code: u64) -> OtaManifest {
        OtaManifest {
            schema_version: 1,
            published_at: None,
            notes: None,
            app: Some(OtaAppArtifact {
                version: version.into(),
                version_code: Some(code),
                apk_url: "app.apk".into(),
                apk_sha256: "0".repeat(64),
                apk_size: None,
            }),
            web: Some(OtaWebArtifact {
                version: version.into(),
                bundle_url: "web.tar.gz".into(),
                bundle_sha256: "0".repeat(64),
                bundle_size: None,
                min_app_version: Some(version.into()),
            }),
        }
    }

    #[test]
    fn stale_manifest_never_prompts_downgrade_or_same_version() {
        // Kyra's case: v1.4.29 installed, cached manifest still v1.4.28.
        let stale = manifest_for("1.4.28", 48);
        assert_eq!(
            evaluate_manifest(&stale, "1.4.29", 49, "1.4.29"),
            (false, false, false)
        );
        // Same version + same build (the version_code lag that looped the
        // prompt) must not prompt either.
        let same = manifest_for("1.4.29", 49);
        assert_eq!(
            evaluate_manifest(&same, "1.4.29", 49, "1.4.29"),
            (false, false, false)
        );
        // A stale .ota_meta web version must not make an older web bundle
        // look like an update over the installed app.
        assert_eq!(
            evaluate_manifest(&stale, "1.4.29", 49, "1.4.27"),
            (false, false, false)
        );
        // A genuinely newer release still prompts (web bundle requires
        // the newer app first, since its min_app_version is itself).
        let newer = manifest_for("1.4.30", 50);
        assert_eq!(
            evaluate_manifest(&newer, "1.4.29", 49, "1.4.29"),
            (false, true, true)
        );
    }

    #[test]
    fn sanitize_clears_pending_prompt_after_install() {
        let mut check = OtaCheckResult {
            checked_at: String::new(),
            feed_url: String::new(),
            resolved_feed_url: String::new(),
            app_version: "1.4.28".into(),
            version_code: 48,
            web_version: "1.4.28".into(),
            web_update_available: true,
            app_update_available: true,
            web_requires_app_update: false,
            notes: String::new(),
            published_at: None,
            manifest: manifest_for("1.4.28", 48),
        };
        sanitize_check_result(&mut check, CURRENT_APP_VERSION);
        assert!(!check.web_update_available);
        assert!(!check.app_update_available);
        assert_eq!(check.app_version, CURRENT_APP_VERSION);
        assert_eq!(check.version_code, CURRENT_VERSION_CODE);
    }

    #[test]
    fn stale_web_ota_meta_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("index.html"), "<html></html>").unwrap();
        write_web_ota_meta(
            tmp.path(),
            &WebOtaMeta {
                web_version: "1.4.28".into(),
                base_app_version: "1.4.27".into(),
                sha256: String::new(),
                applied_at: String::new(),
            },
        )
        .unwrap();
        assert_eq!(
            current_web_version(tmp.path()),
            (CURRENT_APP_VERSION.to_string(), false)
        );
    }

    #[test]
    fn resolves_github_and_custom_feeds() {
        assert_eq!(
            resolve_feed_url("alice/saisoe-code").unwrap(),
            "https://github.com/alice/saisoe-code/releases/latest/download/manifest.json"
        );
        assert_eq!(
            resolve_feed_url("https://github.com/alice/saisoe-code/").unwrap(),
            "https://github.com/alice/saisoe-code/releases/latest/download/manifest.json"
        );
        assert_eq!(
            resolve_feed_url("https://updates.example.com/saisoe/manifest.json").unwrap(),
            "https://updates.example.com/saisoe/manifest.json"
        );
        assert_eq!(
            resolve_feed_url(DEFAULT_OTA_FEED_URL).unwrap(),
            "https://github.com/volvasight/saisoe-code/releases/latest/download/manifest.json"
        );
        assert!(resolve_feed_url("not-a-valid-feed").is_err());
        assert_eq!(
            resolve_asset_url(
                "https://github.com/alice/saisoe/releases/latest/download/manifest.json",
                "saisoe-web-v0.9.1.tar.gz"
            )
            .unwrap(),
            "https://github.com/alice/saisoe/releases/latest/download/saisoe-web-v0.9.1.tar.gz"
        );
    }

    #[test]
    fn rejects_path_traversal_and_symlinks_in_web_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let mut raw_tar = Vec::new();
        {
            let data = b"evil";
            let mut hdr = Header::new_gnu();
            let path_bytes = b"../escape.txt";
            hdr.as_old_mut().name[..path_bytes.len()].copy_from_slice(path_bytes);
            hdr.set_size(data.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_entry_type(EntryType::Regular);
            hdr.set_cksum();
            raw_tar.extend_from_slice(hdr.as_bytes());
            raw_tar.extend_from_slice(data);
            raw_tar.resize(raw_tar.len() + (512 - data.len()), 0);
            raw_tar.resize(raw_tar.len() + 1024, 0);
        }
        let mut buf = Vec::new();
        {
            let mut enc = GzEncoder::new(&mut buf, Compression::default());
            enc.write_all(&raw_tar).unwrap();
            enc.finish().unwrap();
        }
        assert!(extract_web_tar_gz_safe(&buf, &tmp.path().join("out")).is_err());

        let mut sym_buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut sym_buf, Compression::default());
            let mut tb = Builder::new(enc);
            let mut hdr = Header::new_gnu();
            hdr.set_entry_type(EntryType::Symlink);
            hdr.set_size(0);
            hdr.set_mode(0o777);
            hdr.set_cksum();
            tb.append_link(&mut hdr, "index.html", "/etc/passwd")
                .unwrap();
            tb.finish().unwrap();
        }
        assert!(extract_web_tar_gz_safe(&sym_buf, &tmp.path().join("out2")).is_err());
    }
}
