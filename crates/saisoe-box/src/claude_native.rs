use crate::pkg::{bootstrap_prefix, ensure_dns_files};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

pub const CLAUDE_RELEASES_BASE: &str = "https://downloads.claude.ai/claude-code-releases";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeClaudeStatus {
    pub glibc_installed: bool,
    pub host_glibc_available: bool,
    pub bash_installed: bool,
    pub dns_configured: bool,
    pub claude_installed: bool,
    pub claude_version: Option<String>,
    pub claude_sha256: Option<String>,
    pub platform: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeClaudeInstallResult {
    pub version: String,
    pub platform: String,
    pub sha256: String,
    pub size: u64,
    pub binary_path: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NativeClaudeMeta {
    version: String,
    platform: String,
    sha256: String,
    size: u64,
}

pub fn detect_claude_platform() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "linux-x64"
    } else {
        "linux-arm64"
    }
}

fn claude_home_root(prefix: &Path) -> PathBuf {
    prefix.join("home/.local/share/claude")
}

fn claude_meta_path(prefix: &Path) -> PathBuf {
    claude_home_root(prefix).join("saisoe-native.json")
}

pub fn inspect_native_claude_status(prefix: &Path) -> NativeClaudeStatus {
    let glibc_installed = prefix.join("glibc/lib/ld-linux-aarch64.so.1").exists()
        && prefix.join("glibc/lib/libc.so.6").exists();
    let host_glibc_available = cfg!(all(target_os = "linux", target_arch = "x86_64"))
        && Path::new("/lib64/ld-linux-x86-64.so.2").exists();
    let bash_installed = prefix.join("bin/bash").symlink_metadata().is_ok();
    let dns_configured = prefix.join("glibc/etc/resolv.conf").exists();

    let current_link = claude_home_root(prefix).join("current");
    let wrapper = prefix.join("bin/claude");
    let current_exists = std::fs::canonicalize(&current_link)
        .map(|p| p.is_file())
        .unwrap_or(false)
        || current_link.is_file();
    let claude_installed = current_exists && wrapper.exists();

    let meta: Option<NativeClaudeMeta> = std::fs::read_to_string(claude_meta_path(prefix))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let claude_version = meta.as_ref().map(|m| m.version.clone()).or_else(|| {
        std::fs::read_link(&current_link)
            .ok()
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().to_string()))
    });
    let claude_sha256 = meta.map(|m| m.sha256);

    NativeClaudeStatus {
        glibc_installed,
        host_glibc_available,
        bash_installed,
        dns_configured,
        claude_installed,
        claude_version,
        claude_sha256,
        platform: detect_claude_platform().to_string(),
        wrapper_path: wrapper.to_string_lossy().to_string(),
    }
}

/// Sourced by Claude Code before each Bash command through `CLAUDE_ENV_FILE`.
///
/// Claude shadows `grep`, `find` and `rg` with functions that re-run its own
/// executable. Started through the glibc loader, `/proc/self/exe` is the loader, so
/// those functions fail. Removing them restores the commands installed in the prefix
/// without modifying the official binary.
///
/// The wrapper unsets `LD_LIBRARY_PATH` for the glibc engine, so the bionic
/// `$PREFIX/bin/bash` Claude spawns cannot find `libandroid-support.so`.
/// Restoring `$PREFIX/lib` here fixes the Bash tool without leaking the path
/// into the engine process.
const CLAUDE_ENV_SCRIPT: &str = concat!(
    "unset -f grep find rg 2>/dev/null || :\n",
    "if [ -n \"${PREFIX:-}\" ] && [ -d \"$PREFIX/lib\" ]; then\n  case \":${LD_LIBRARY_PATH:-}:\" in\n    *\":$PREFIX/lib:\"*) ;;\n    *) export LD_LIBRARY_PATH=\"$PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\" ;;\n  esac\nfi\n"
);

/// Rewrites the launcher of an existing installation so app updates reach it without
/// reinstalling Claude Code. Launchers not written by SaIsoE Code are left alone.
pub fn refresh_claude_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<bool> {
    let is_ours = std::fs::read_to_string(prefix.join("bin/claude"))
        .is_ok_and(|script| script.contains("[SaIsoE Code]"));
    if !is_ours {
        return Ok(false);
    }
    write_claude_native_wrapper(prefix, target_pkg)?;
    Ok(true)
}

pub fn write_claude_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
    let pkg_str = target_pkg;
    let shebang = if prefix.to_string_lossy().starts_with("/data/") {
        format!("#!/data/data/{pkg_str}/files/usr/bin/sh")
    } else {
        "#!/bin/sh".to_string()
    };

    let prefix_snippet = crate::prefix::prefix_dir_snippet("..");
    let script = format!(
        "{shebang}\n\
         {prefix_snippet}\
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
         CLAUDE_ELF=\"$HOME_DIR/.local/share/claude/current\"\n\
         if [ ! -x \"$CLAUDE_ELF\" ]; then\n\
           echo \"[SaIsoE Code] Official Claude Code binary not found at $CLAUDE_ELF\"\n\
           echo \"Open Settings -> Claude Code -> Native glibc -> 2. Download Official Claude Code\"\n\
           exit 1\n\
         fi\n\
         unset LD_LIBRARY_PATH\n\
         unset LD_PRELOAD\n\
         export PREFIX=\"$PREFIX_DIR\"\n\
         export HOME=\"$HOME_DIR\"\n\
         export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
         export CLAUDE_CODE_TMPDIR=\"${{CLAUDE_CODE_TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
         if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
           export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\" GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\" CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\" REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\" NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"\n\
           export NODE_EXTRA_CA_CERTS=\"${{NODE_EXTRA_CA_CERTS:-$PREFIX_DIR/etc/tls/cert.pem}}\"\n\
         fi\n\
         if [ -x \"$PREFIX_DIR/bin/saisoe-open-url\" ]; then\n\
           export BROWSER=\"${{BROWSER:-$PREFIX_DIR/bin/saisoe-open-url}}\"\n\
         elif [ -x \"$PREFIX_DIR/bin/xdg-open\" ]; then\n\
           export BROWSER=\"${{BROWSER:-$PREFIX_DIR/bin/xdg-open}}\"\n\
         fi\n\
         if [ -x \"$PREFIX_DIR/bin/saisoe/bash\" ]; then\n\
           export SHELL=\"$PREFIX_DIR/bin/saisoe/bash\"\n\
           export CLAUDE_CODE_SHELL=\"$PREFIX_DIR/bin/saisoe/bash\"\n\
         fi\n\
         export DISABLE_AUTOUPDATER=\"${{DISABLE_AUTOUPDATER:-1}}\"\n\
         if [ -f \"$PREFIX_DIR/etc/claude-env.sh\" ]; then\n\
           export CLAUDE_ENV_FILE=\"${{CLAUDE_ENV_FILE:-$PREFIX_DIR/etc/claude-env.sh}}\"\n\
         fi\n\
         if [ -f \"$PREFIX_DIR/etc/shell-env.sh\" ]; then\n\
           export BASH_ENV=\"${{BASH_ENV:-$PREFIX_DIR/etc/shell-env.sh}}\"\n\
           export ENV=\"${{ENV:-$PREFIX_DIR/etc/shell-env.sh}}\"\n\
         fi\n\
         if [ -x \"$PREFIX_DIR/bin/rg\" ]; then\n\
           export USE_BUILTIN_RIPGREP=\"${{USE_BUILTIN_RIPGREP:-0}}\"\n\
         fi\n\
         LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" 2>/dev/null || true\n\
         if [ -x \"$PREFIX_DIR/glibc/lib/ld-linux-aarch64.so.1\" ]; then\n\
           exec \"$PREFIX_DIR/glibc/lib/ld-linux-aarch64.so.1\" --library-path \"$PREFIX_DIR/glibc/lib\" \"$CLAUDE_ELF\" \"$@\"\n\
         elif [ -x \"/lib64/ld-linux-x86-64.so.2\" ]; then\n\
           exec \"/lib64/ld-linux-x86-64.so.2\" --library-path \"/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu\" \"$CLAUDE_ELF\" \"$@\"\n\
         else\n\
           echo \"[SaIsoE Code] Native glibc loader not installed.\"\n\
           echo \"Open Settings -> Claude Code -> Native glibc -> 1. Install Native glibc + bash\"\n\
           exit 1\n\
         fi\n"
    );

    let env_script = prefix.join("etc/claude-env.sh");
    if let Some(parent) = env_script.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    crate::prefix::remove_path_any(&env_script)?;
    std::fs::write(&env_script, CLAUDE_ENV_SCRIPT).context("write etc/claude-env.sh")?;
    crate::prefix::write_shell_env_script(prefix)?;

    let bin_wrapper = prefix.join("bin/claude");
    if let Some(parent) = bin_wrapper.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    write_exec_file(&bin_wrapper, &script)?;

    let local_wrapper = prefix.join("home/.local/bin/claude");
    if let Some(parent) = local_wrapper.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    let prefix_snippet = crate::prefix::prefix_dir_snippet("../../..");
    let local_script = format!(
        "{shebang}\n\
         {prefix_snippet}\
         if [ -x \"$PREFIX_DIR/bin/claude\" ]; then\n\
           exec \"$PREFIX_DIR/bin/claude\" \"$@\"\n\
         fi\n\
         echo \"[SaIsoE Code] $PREFIX_DIR/bin/claude not found.\"\n\
         exit 1\n"
    );
    write_exec_file(&local_wrapper, &local_script)?;

    Ok(bin_wrapper)
}

fn write_exec_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        crate::prefix::ensure_dir(parent)
            .with_context(|| format!("create wrapper directory {}", parent.display()))?;
    }
    crate::prefix::remove_path_any(path)
        .with_context(|| format!("clear leftover wrapper {}", path.display()))?;
    std::fs::write(path, content).with_context(|| format!("write wrapper {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn is_valid_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    if parts.len() < 3 {
        return false;
    }
    parts[0].chars().all(|c| c.is_ascii_digit())
        && !parts[0].is_empty()
        && parts[1].chars().all(|c| c.is_ascii_digit())
        && !parts[1].is_empty()
        && parts[2]
            .split('-')
            .next()
            .map(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false)
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha256_file_blocking(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn stream_download_with_sha256<F>(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    progress_label: &str,
    step_bytes: u64,
    on_log: &mut F,
) -> Result<(String, u64)>
where
    F: FnMut(String) + Send,
{
    let mut resp = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {} downloading {url}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);
    crate::prefix::remove_path_any(dest)
        .with_context(|| format!("clear leftover {}", dest.display()))?;
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(|| format!("create {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut next_log = step_bytes;

    while let Some(chunk) = resp.chunk().await.with_context(|| format!("read {url}"))? {
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if downloaded >= next_log {
            if total > 0 {
                let pct = (downloaded * 100) / total;
                on_log(format!(
                    "{progress_label}: {} MB / {} MB ({pct}%)",
                    downloaded / (1024 * 1024),
                    total / (1024 * 1024)
                ));
            } else {
                on_log(format!(
                    "{progress_label}: {} MB downloaded",
                    downloaded / (1024 * 1024)
                ));
            }
            next_log = downloaded + step_bytes;
        }
    }
    file.flush().await?;
    Ok((hex::encode(hasher.finalize()), downloaded))
}

fn update_current_symlink(versions_dir: &Path, version: &str) -> Result<()> {
    let current = versions_dir
        .parent()
        .ok_or_else(|| anyhow!("missing parent directory for versions"))?
        .join("current");
    let rel = format!("versions/{version}");
    let tmp_link = current.with_file_name(".current.tmp");
    crate::prefix::remove_path_any(&tmp_link)
        .with_context(|| format!("clear leftover {}", tmp_link.display()))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&rel, &tmp_link)
        .with_context(|| format!("link current -> {rel}"))?;
    #[cfg(not(unix))]
    std::fs::copy(versions_dir.join(version), &tmp_link)
        .with_context(|| format!("copy current binary {rel}"))?;
    crate::prefix::replace_path(&tmp_link, &current)
        .with_context(|| format!("install current link {}", current.display()))?;
    Ok(())
}

pub async fn install_official_claude_native<F>(
    prefix: &Path,
    target_pkg: &str,
    platform_override: Option<&str>,
    base_url_override: Option<&str>,
    mut on_log: F,
) -> Result<NativeClaudeInstallResult>
where
    F: FnMut(String) + Send,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;

    let platform = platform_override.unwrap_or(detect_claude_platform());
    let base = base_url_override
        .unwrap_or(CLAUDE_RELEASES_BASE)
        .trim_end_matches('/');

    let http = reqwest::Client::builder()
        .user_agent("saisoe-box/0.4.0 (Android ARM64)")
        .build()
        .unwrap_or_default();

    on_log(format!(
        "Checking official Anthropic releases ({platform})..."
    ));
    let version = http
        .get(format!("{base}/latest"))
        .send()
        .await
        .context("fetch latest Claude Code version")?
        .error_for_status()
        .context("latest version HTTP error")?
        .text()
        .await?
        .trim()
        .to_string();

    if !is_valid_version(&version) {
        return Err(anyhow!(
            "unexpected latest version string from {base}/latest: {version}"
        ));
    }

    on_log(format!("Latest official Claude Code version: {version}"));
    let manifest: Value = http
        .get(format!("{base}/{version}/manifest.json"))
        .send()
        .await
        .context("fetch official manifest.json")?
        .error_for_status()
        .context("manifest.json HTTP error")?
        .json()
        .await
        .context("parse manifest.json")?;

    let plat_obj = manifest
        .get("platforms")
        .and_then(|p| p.get(platform))
        .ok_or_else(|| anyhow!("platform `{platform}` missing from official manifest.json"))?;
    let expected_sha = plat_obj
        .get("checksum")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let expected_size = plat_obj.get("size").and_then(Value::as_u64).unwrap_or(0);

    if !is_hex_sha256(&expected_sha) {
        return Err(anyhow!("invalid checksum in manifest.json for {platform}"));
    }

    let claude_root = claude_home_root(prefix);
    let versions_dir = claude_root.join("versions");
    crate::prefix::ensure_dir(&versions_dir)?;
    let final_bin = versions_dir.join(&version);

    if final_bin.is_file() {
        let bin_check = final_bin.clone();
        let existing_sha = tokio::task::spawn_blocking(move || sha256_file_blocking(&bin_check))
            .await
            .context("join sha256 task")??;
        if existing_sha == expected_sha {
            on_log(format!(
                "Claude Code {version} already installed & SHA-256 verified."
            ));
            update_current_symlink(&versions_dir, &version)?;
            let meta = NativeClaudeMeta {
                version: version.clone(),
                platform: platform.to_string(),
                sha256: expected_sha.clone(),
                size: expected_size,
            };
            crate::prefix::remove_path_any(&claude_meta_path(prefix))?;
            std::fs::write(
                claude_meta_path(prefix),
                serde_json::to_string_pretty(&meta)?,
            )
            .context("write Claude install metadata")?;
            let wrapper_path = write_claude_native_wrapper(prefix, target_pkg)?;
            return Ok(NativeClaudeInstallResult {
                version,
                platform: platform.to_string(),
                sha256: expected_sha,
                size: expected_size,
                binary_path: final_bin.to_string_lossy().to_string(),
                wrapper_path: wrapper_path.to_string_lossy().to_string(),
            });
        }
    }

    let tmp_bin = versions_dir.join(format!("{version}.tmp"));
    let tmp_zst = versions_dir.join(format!("{version}.zst.tmp"));
    let mut verified = false;
    let mut final_size = expected_size;

    // Try compressed claude.zst first (~130 MB vs ~350 MB).
    if let Ok(resp) = http
        .get(format!("{base}/{version}/manifest.zst.json"))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(zst_manifest) = resp.json::<Value>().await {
                let zst_sha = zst_manifest
                    .get("platforms")
                    .and_then(|p| p.get(platform))
                    .and_then(|p| p.get("checksum"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if is_hex_sha256(&zst_sha) {
                    on_log(format!("Downloading compressed {platform}/claude.zst..."));
                    match stream_download_with_sha256(
                        &http,
                        &format!("{base}/{version}/{platform}/claude.zst"),
                        &tmp_zst,
                        "Downloading claude.zst",
                        10 * 1024 * 1024,
                        &mut on_log,
                    )
                    .await
                    {
                        Ok((got_zst_sha, _)) if got_zst_sha == zst_sha => {
                            on_log("Verified claude.zst SHA-256. Decompressing...".to_string());
                            let src = tmp_zst.clone();
                            let dst = tmp_bin.clone();
                            let decomp_res =
                                tokio::task::spawn_blocking(move || -> Result<(String, u64)> {
                                    let in_file = std::fs::File::open(&src)?;
                                    let mut dec = ruzstd::StreamingDecoder::new(
                                        BufReader::with_capacity(64 * 1024, in_file),
                                    )
                                    .map_err(|e| anyhow!("init zstd decoder: {e}"))?;
                                    crate::prefix::remove_path_any(&dst)?;
                                    let mut out_file = std::fs::File::create(&dst)
                                        .context("create decompressed Claude binary")?;
                                    let mut hasher = Sha256::new();
                                    let mut buf = vec![0u8; 64 * 1024];
                                    let mut written: u64 = 0;
                                    if expected_size > 0 {
                                        let mut limited = (&mut dec).take(expected_size);
                                        loop {
                                            let n = limited.read(&mut buf)?;
                                            if n == 0 {
                                                break;
                                            }
                                            out_file.write_all(&buf[..n])?;
                                            hasher.update(&buf[..n]);
                                            written += n as u64;
                                        }
                                    } else {
                                        loop {
                                            let n = dec.read(&mut buf)?;
                                            if n == 0 {
                                                break;
                                            }
                                            out_file.write_all(&buf[..n])?;
                                            hasher.update(&buf[..n]);
                                            written += n as u64;
                                        }
                                    }
                                    out_file.flush()?;
                                    Ok((hex::encode(hasher.finalize()), written))
                                })
                                .await
                                .context("join zstd decompress task")?;
                            let _ = std::fs::remove_file(&tmp_zst);
                            match decomp_res {
                                Ok((got_sha, written)) if got_sha == expected_sha => {
                                    on_log(format!(
                                        "Decompressed & SHA-256 verified ({written} bytes)."
                                    ));
                                    final_size = written;
                                    verified = true;
                                }
                                Ok((got_sha, _)) => {
                                    let _ = std::fs::remove_file(&tmp_bin);
                                    on_log(format!(
                                        "Decompressed SHA-256 mismatch ({got_sha}); falling back to uncompressed binary..."
                                    ));
                                }
                                Err(e) => {
                                    let _ = std::fs::remove_file(&tmp_bin);
                                    on_log(format!(
                                        "zstd decompression warning ({e}); falling back to uncompressed binary..."
                                    ));
                                }
                            }
                        }
                        Ok((got_zst_sha, _)) => {
                            let _ = std::fs::remove_file(&tmp_zst);
                            on_log(format!(
                                "claude.zst checksum mismatch ({got_zst_sha}); falling back to uncompressed binary..."
                            ));
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp_zst);
                            on_log(format!(
                                "claude.zst unavailable ({e}); falling back to uncompressed binary..."
                            ));
                        }
                    }
                }
            }
        }
    }

    if !verified {
        on_log(format!("Downloading official {platform}/claude binary..."));
        let (got_sha, written) = stream_download_with_sha256(
            &http,
            &format!("{base}/{version}/{platform}/claude"),
            &tmp_bin,
            "Downloading claude",
            15 * 1024 * 1024,
            &mut on_log,
        )
        .await
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp_bin);
        })?;
        if got_sha != expected_sha {
            let _ = std::fs::remove_file(&tmp_bin);
            return Err(anyhow!(
                "SHA-256 verification failed for Claude Code {version}: expected {expected_sha}, got {got_sha}"
            ));
        }
        final_size = written;
        on_log(format!("SHA-256 verified ({written} bytes)."));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    crate::prefix::replace_path(&tmp_bin, &final_bin)?;
    update_current_symlink(&versions_dir, &version)?;

    let meta = NativeClaudeMeta {
        version: version.clone(),
        platform: platform.to_string(),
        sha256: expected_sha.clone(),
        size: final_size,
    };
    crate::prefix::remove_path_any(&claude_meta_path(prefix))?;
    std::fs::write(
        claude_meta_path(prefix),
        serde_json::to_string_pretty(&meta)?,
    )
    .context("write Claude install metadata")?;

    let wrapper_path = write_claude_native_wrapper(prefix, target_pkg)?;
    on_log(format!(
        "Installed official Claude Code {version} (SHA-256: {expected_sha})"
    ));

    Ok(NativeClaudeInstallResult {
        version,
        platform: platform.to_string(),
        sha256: expected_sha,
        size: final_size,
        binary_path: final_bin.to_string_lossy().to_string(),
        wrapper_path: wrapper_path.to_string_lossy().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn inspects_native_claude_status_and_writes_valid_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        std::fs::create_dir_all(prefix.join("glibc/lib")).unwrap();
        std::fs::create_dir_all(prefix.join("glibc/etc")).unwrap();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("home/.local/share/claude/versions")).unwrap();

        std::fs::write(prefix.join("glibc/lib/ld-linux-aarch64.so.1"), "ld").unwrap();
        std::fs::write(prefix.join("glibc/lib/libc.so.6"), "libc").unwrap();
        std::fs::write(prefix.join("bin/bash"), "bash").unwrap();
        std::fs::write(prefix.join("glibc/etc/resolv.conf"), "nameserver 1.1.1.1\n").unwrap();

        let ver_bin = prefix.join("home/.local/share/claude/versions/2.1.358");
        std::fs::write(&ver_bin, "#!/bin/sh\necho ok\n").unwrap();
        update_current_symlink(&prefix.join("home/.local/share/claude/versions"), "2.1.358")
            .unwrap();

        let wrapper = write_claude_native_wrapper(prefix, "id.volvasight.saisoecode").unwrap();
        assert!(wrapper.exists());
        assert!(prefix.join("home/.local/bin/claude").exists());

        #[cfg(unix)]
        {
            let out = std::process::Command::new("sh")
                .arg("-n")
                .arg(&wrapper)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "wrapper syntax error: {:?}",
                out.stderr
            );
        }

        let status = inspect_native_claude_status(prefix);
        assert!(status.glibc_installed);
        assert!(status.bash_installed);
        assert!(status.dns_configured);
        assert!(status.claude_installed);
        assert_eq!(status.claude_version.as_deref(), Some("2.1.358"));
    }

    #[cfg(unix)]
    #[test]
    fn refreshed_wrapper_restores_system_search_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let claude_dir = prefix.join("home/.local/share/claude");
        for dir in ["glibc/lib", "bin"] {
            std::fs::create_dir_all(prefix.join(dir)).unwrap();
        }
        std::fs::create_dir_all(&claude_dir).unwrap();
        let loader = "#!/bin/sh\necho \"$CLAUDE_ENV_FILE $USE_BUILTIN_RIPGREP\"\n";
        write_exec_file(&prefix.join("glibc/lib/ld-linux-aarch64.so.1"), loader).unwrap();
        write_exec_file(&claude_dir.join("current"), "elf").unwrap();
        write_exec_file(&prefix.join("bin/rg"), "rg").unwrap();

        let wrapper = prefix.join("bin/claude");
        write_exec_file(&wrapper, "#!/bin/sh\necho custom\n").unwrap();
        assert!(!refresh_claude_native_wrapper(prefix, "id.volvasight.saisoecode").unwrap());
        assert!(std::fs::read_to_string(&wrapper)
            .unwrap()
            .contains("custom"));

        write_exec_file(&wrapper, "#!/bin/sh\necho '[SaIsoE Code] old'\n").unwrap();
        assert!(refresh_claude_native_wrapper(prefix, "id.volvasight.saisoecode").unwrap());

        let run = |user_env_file: Option<&str>| {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg(&wrapper)
                .env("PREFIX", prefix)
                .env("HOME", prefix.join("home"))
                .env_remove("CLAUDE_ENV_FILE")
                .env_remove("USE_BUILTIN_RIPGREP");
            if let Some(file) = user_env_file {
                cmd.env("CLAUDE_ENV_FILE", file);
            }
            String::from_utf8(cmd.output().unwrap().stdout).unwrap()
        };
        let env_script = prefix.join("etc/claude-env.sh");
        assert_eq!(run(None).trim(), format!("{} 0", env_script.display()));
        assert_eq!(run(Some("/custom.sh")).trim(), "/custom.sh 0");

        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg("grep() { echo shadowed; }; . \"$0\"; echo beta | grep beta")
            .arg(&env_script)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "beta");

        // The env script also restores $PREFIX/lib on LD_LIBRARY_PATH so the
        // bionic prefix bash can find libandroid-support.so, idempotently.
        std::fs::create_dir_all(prefix.join("lib")).unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(". \"$0\"; . \"$0\"; echo \"$LD_LIBRARY_PATH\"")
            .arg(&env_script)
            .env("PREFIX", prefix)
            .env_remove("LD_LIBRARY_PATH")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            prefix.join("lib").to_string_lossy()
        );
        assert!(prefix.join("etc/shell-env.sh").exists());
        assert!(prefix.join("bin/saisoe/bash").exists());
        // Claude only honours SHELL/CLAUDE_CODE_SHELL with basename bash/zsh.
        let wrapper_text = std::fs::read_to_string(&wrapper).unwrap();
        assert!(wrapper_text.contains("export SHELL=\"$PREFIX_DIR/bin/saisoe/bash\""));
        assert!(wrapper_text.contains("export CLAUDE_CODE_SHELL=\"$PREFIX_DIR/bin/saisoe/bash\""));
    }

    #[tokio::test]
    async fn installs_and_verifies_official_claude_from_mock_server() {
        let payload = b"#!/bin/sh\necho 2.1.999\n".to_vec();
        let good_sha = hex::encode(Sha256::digest(&payload));
        let bad_sha = "0".repeat(64);

        async fn serve_mock(payload: Vec<u8>, sha: String) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let payload = payload.clone();
                    let sha = sha.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, ctype, body): (&str, &str, Vec<u8>) = match path {
                            "/latest" => ("200 OK", "text/plain", b"2.1.999".to_vec()),
                            "/2.1.999/manifest.json" => (
                                "200 OK",
                                "application/json",
                                format!(
                                    r#"{{"platforms":{{"linux-arm64":{{"binary":"claude","checksum":"{sha}","size":{}}}}}}}"#,
                                    payload.len()
                                )
                                .into_bytes(),
                            ),
                            "/2.1.999/linux-arm64/claude" => {
                                ("200 OK", "application/octet-stream", payload)
                            }
                            _ => ("404 Not Found", "text/plain", b"missing".to_vec()),
                        };
                        let hdr = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&body).await;
                    });
                }
            });
            format!("http://127.0.0.1:{port}")
        }

        // Happy path
        let good_url = serve_mock(payload.clone(), good_sha.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let mut logs = Vec::new();
        let res = install_official_claude_native(
            tmp.path(),
            "id.volvasight.saisoecode",
            Some("linux-arm64"),
            Some(&good_url),
            |l| logs.push(l),
        )
        .await
        .unwrap();
        assert_eq!(res.version, "2.1.999");
        assert_eq!(res.sha256, good_sha);
        assert!(tmp.path().join("bin/claude").exists());
        assert!(tmp.path().join("home/.local/bin/claude").exists());
        let st = inspect_native_claude_status(tmp.path());
        assert!(st.claude_installed);
        assert_eq!(st.claude_sha256.as_deref(), Some(good_sha.as_str()));

        // Mismatch path must fail & leave no .tmp file
        let bad_url = serve_mock(payload, bad_sha).await;
        let tmp_bad = tempfile::tempdir().unwrap();
        let err = install_official_claude_native(
            tmp_bad.path(),
            "id.volvasight.saisoecode",
            Some("linux-arm64"),
            Some(&bad_url),
            |_| {},
        )
        .await;
        assert!(err.is_err());
        assert!(!tmp_bad
            .path()
            .join("home/.local/share/claude/versions/2.1.999.tmp")
            .exists());
        assert!(!tmp_bad
            .path()
            .join("home/.local/share/claude/versions/2.1.999")
            .exists());
    }
}
