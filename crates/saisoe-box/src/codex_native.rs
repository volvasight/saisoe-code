use crate::pkg::{bootstrap_prefix, ensure_dns_files};
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use tar::Archive;
use tokio::io::AsyncWriteExt;

pub const CODEX_RELEASES_BASE: &str = "https://github.com/openai/codex/releases";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeCodexStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub sha256: Option<String>,
    pub platform: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeCodexInstallResult {
    pub version: String,
    pub platform: String,
    pub sha256: String,
    pub size: u64,
    pub binary_path: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NativeCodexMeta {
    version: String,
    platform: String,
    sha256: String,
    size: u64,
}

pub fn detect_codex_target() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        return "x86_64-unknown-linux-musl";
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        return "aarch64-unknown-linux-musl";
    }
}

fn codex_home_root(prefix: &Path) -> PathBuf {
    prefix.join("home/.local/share/codex")
}

fn codex_meta_path(prefix: &Path) -> PathBuf {
    codex_home_root(prefix).join("saisoe-native.json")
}

pub fn inspect_native_codex_status(prefix: &Path) -> NativeCodexStatus {
    let current_link = codex_home_root(prefix).join("current");
    let wrapper = prefix.join("bin/codex");
    let local_wrapper = prefix.join("home/.local/bin/codex");
    let current_exists = std::fs::canonicalize(&current_link)
        .map(|p| p.is_file())
        .unwrap_or(false)
        || current_link.is_file();
    let installed = current_exists && (wrapper.exists() || local_wrapper.exists());

    let meta: Option<NativeCodexMeta> = std::fs::read_to_string(codex_meta_path(prefix))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let version = meta.as_ref().map(|m| m.version.clone()).or_else(|| {
        std::fs::read_link(&current_link)
            .ok()
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().to_string()))
    });
    let sha256 = meta.map(|m| m.sha256);

    NativeCodexStatus {
        installed,
        version,
        sha256,
        platform: detect_codex_target().to_string(),
        wrapper_path: wrapper.to_string_lossy().to_string(),
    }
}

/// Rewrites the launcher of an existing installation so app updates reach it
/// without reinstalling Codex. Launchers not written by SaIsoE Code are left alone.
pub fn refresh_codex_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<bool> {
    let is_ours = std::fs::read_to_string(prefix.join("bin/codex"))
        .is_ok_and(|script| script.contains("[SaIsoE Code]"));
    if !is_ours {
        return Ok(false);
    }
    write_codex_native_wrapper(prefix, target_pkg)?;
    Ok(true)
}

pub fn write_codex_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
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
         CODEX_ELF=\"$HOME_DIR/.local/share/codex/current\"\n\
         if [ ! -x \"$CODEX_ELF\" ]; then\n\
           echo \"[SaIsoE Code] Official Codex CLI binary not found at $CODEX_ELF\"\n\
           echo \"Open Settings -> Engines -> Codex CLI to install.\"\n\
           exit 1\n\
         fi\n\
         unset LD_PRELOAD\n\
         unset LD_LIBRARY_PATH\n\
         export PREFIX=\"$PREFIX_DIR\"\n\
         export HOME=\"$HOME_DIR\"\n\
         export CODEX_HOME=\"${{CODEX_HOME:-$HOME_DIR/.codex}}\"\n\
         export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
         if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
           export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\" GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\" CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\" REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\" NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"\n\
         fi\n\
         if [ -x \"$PREFIX_DIR/bin/saisoe-open-url\" ]; then\n\
           export BROWSER=\"${{BROWSER:-$PREFIX_DIR/bin/saisoe-open-url}}\"\n\
         elif [ -x \"$PREFIX_DIR/bin/xdg-open\" ]; then\n\
           export BROWSER=\"${{BROWSER:-$PREFIX_DIR/bin/xdg-open}}\"\n\
         fi\n\
         if [ -x \"$PREFIX_DIR/bin/saisoe/bash\" ]; then\n\
           export SHELL=\"$PREFIX_DIR/bin/saisoe/bash\"\n\
         fi\n\
         if [ -f \"$PREFIX_DIR/etc/shell-env.sh\" ]; then\n\
           export BASH_ENV=\"${{BASH_ENV:-$PREFIX_DIR/etc/shell-env.sh}}\"\n\
           export ENV=\"${{ENV:-$PREFIX_DIR/etc/shell-env.sh}}\"\n\
         fi\n\
         LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" \"$CODEX_HOME\" 2>/dev/null || true\n\
         exec \"$CODEX_ELF\" \"$@\"\n"
    );

    crate::prefix::write_shell_env_script(prefix)?;

    let bin_wrapper = prefix.join("bin/codex");
    if let Some(parent) = bin_wrapper.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    write_exec_file(&bin_wrapper, &script)?;

    let local_wrapper = prefix.join("home/.local/bin/codex");
    if let Some(parent) = local_wrapper.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    let prefix_snippet = crate::prefix::prefix_dir_snippet("../../..");
    let local_script = format!(
        "{shebang}\n\
         {prefix_snippet}\
         if [ -x \"$PREFIX_DIR/bin/codex\" ]; then\n\
           exec \"$PREFIX_DIR/bin/codex\" \"$@\"\n\
         fi\n\
         echo \"[SaIsoE Code] $PREFIX_DIR/bin/codex not found.\"\n\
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

fn extract_codex_tar_gz(archive_path: &Path, dest_bin: &Path) -> Result<u64> {
    let file = std::fs::File::open(archive_path)
        .with_context(|| format!("open {}", archive_path.display()))?;
    let gz = GzDecoder::new(BufReader::with_capacity(64 * 1024, file));
    let mut archive = Archive::new(gz);

    let fallback_path = dest_bin.with_extension("fallback.tmp");
    // tar unpack creates with O_EXCL: a leftover tmp binary from a
    // previous update attempt dies with EEXIST after the whole
    // download (v1.4.18 phone report). Clear both destinations first.
    crate::prefix::remove_path_any(dest_bin)
        .with_context(|| format!("clear leftover {}", dest_bin.display()))?;
    crate::prefix::remove_path_any(&fallback_path)
        .with_context(|| format!("clear leftover {}", fallback_path.display()))?;
    let mut found_exact = false;
    let mut exact_size = 0u64;
    let mut found_fallback = false;
    let mut fallback_size = 0u64;

    for entry in archive.entries().context("read Codex tar.gz entries")? {
        let mut entry = entry.context("read tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("tar entry path")?.to_path_buf();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if file_name == "codex" || file_name.starts_with("codex-") {
            entry.unpack(dest_bin).context("unpack Codex binary")?;
            exact_size = std::fs::metadata(dest_bin)?.len();
            found_exact = true;
            break;
        } else if !found_fallback {
            entry
                .unpack(&fallback_path)
                .context("unpack fallback entry")?;
            fallback_size = std::fs::metadata(&fallback_path)?.len();
            found_fallback = true;
        }
    }

    if found_exact {
        let _ = std::fs::remove_file(&fallback_path);
        return Ok(exact_size);
    }
    if found_fallback {
        crate::prefix::replace_path(&fallback_path, dest_bin)?;
        return Ok(fallback_size);
    }
    Err(anyhow!("Codex archive contained no executable file"))
}

fn sanitize_version_tag(tag: &str) -> Result<(String, String)> {
    let clean_tag = tag.trim().trim_end_matches('/');
    if clean_tag.is_empty()
        || !clean_tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(anyhow!("invalid Codex release tag: `{clean_tag}`"));
    }
    let display = clean_tag
        .strip_prefix("rust-v")
        .or_else(|| clean_tag.strip_prefix('v'))
        .unwrap_or(clean_tag)
        .to_string();
    Ok((clean_tag.to_string(), display))
}

pub async fn install_official_codex_native<F>(
    prefix: &Path,
    target_pkg: &str,
    target_override: Option<&str>,
    base_url_override: Option<&str>,
    mut on_log: F,
) -> Result<NativeCodexInstallResult>
where
    F: FnMut(String) + Send,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;

    let target = target_override.unwrap_or(detect_codex_target());
    let base = base_url_override
        .unwrap_or(CODEX_RELEASES_BASE)
        .trim_end_matches('/');

    let no_redirect = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("saisoe-box/0.7.0 (Android ARM64)")
        .build()
        .unwrap_or_default();
    let http = reqwest::Client::builder()
        .user_agent("saisoe-box/0.7.0 (Android ARM64)")
        .build()
        .unwrap_or_default();

    on_log(format!("Checking OpenAI Codex CLI releases ({target})..."));
    let latest_url = format!("{base}/latest");
    let latest_resp = no_redirect
        .get(&latest_url)
        .send()
        .await
        .with_context(|| format!("GET {latest_url}"))?;

    let raw_tag = if latest_resp.status().is_redirection() {
        let loc = latest_resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| anyhow!("missing Location header from {latest_url}"))?;
        loc.rsplit('/').next().unwrap_or("").trim().to_string()
    } else if latest_resp.status().is_success() {
        latest_resp.text().await?.trim().to_string()
    } else {
        return Err(anyhow!(
            "HTTP {} checking latest Codex CLI release at {latest_url}",
            latest_resp.status()
        ));
    };

    let (tag, version) = sanitize_version_tag(&raw_tag)?;
    on_log(format!("Latest Codex CLI version: {version} (tag {tag})"));

    let download_url = format!("{base}/download/{tag}/codex-{target}.tar.gz");
    let sha_url = format!("{download_url}.sha256");

    let expected_archive_sha = match http.get(&sha_url).send().await {
        Ok(r) if r.status().is_success() => r
            .text()
            .await
            .ok()
            .and_then(|t| t.split_whitespace().next().map(|s| s.to_ascii_lowercase()))
            .filter(|s| is_hex_sha256(s)),
        _ => None,
    };

    let root = codex_home_root(prefix);
    let versions_dir = root.join("versions");
    crate::prefix::ensure_dir(&versions_dir)?;
    let final_bin = versions_dir.join(&version);
    let tmp_archive = versions_dir.join(format!("{version}.tar.gz.tmp"));
    let tmp_bin = versions_dir.join(format!("{version}.tmp"));

    on_log(format!("Downloading codex-{target}.tar.gz..."));
    let mut resp = http
        .get(&download_url)
        .send()
        .await
        .with_context(|| format!("GET {download_url}"))?
        .error_for_status()
        .context("Codex CLI download HTTP error")?;

    let total = resp.content_length().unwrap_or(0);
    crate::prefix::remove_path_any(&tmp_archive)
        .with_context(|| format!("clear leftover {}", tmp_archive.display()))?;
    let mut file = tokio::fs::File::create(&tmp_archive)
        .await
        .with_context(|| format!("create {}", tmp_archive.display()))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let step: u64 = 5 * 1024 * 1024;
    let mut next_log = step;

    while let Some(chunk) = resp.chunk().await.context("read Codex download stream")? {
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if downloaded >= next_log {
            if total > 0 {
                let pct = (downloaded * 100) / total;
                on_log(format!(
                    "Downloading Codex CLI: {} MB / {} MB ({pct}%)",
                    downloaded / (1024 * 1024),
                    total / (1024 * 1024)
                ));
            } else {
                on_log(format!(
                    "Downloading Codex CLI: {} MB downloaded",
                    downloaded / (1024 * 1024)
                ));
            }
            next_log = downloaded + step;
        }
    }
    file.flush().await?;
    drop(file);

    let got_archive_sha = hex::encode(hasher.finalize());
    if let Some(expected) = expected_archive_sha {
        if got_archive_sha != expected {
            let _ = std::fs::remove_file(&tmp_archive);
            return Err(anyhow!(
                "Codex CLI archive SHA-256 mismatch: expected {expected}, got {got_archive_sha}"
            ));
        }
        on_log("Verified Codex CLI archive SHA-256.".to_string());
    }

    on_log("Extracting Codex CLI binary...".to_string());
    let archive_for_extract = tmp_archive.clone();
    let bin_for_extract = tmp_bin.clone();
    let extract_res = tokio::task::spawn_blocking(move || {
        extract_codex_tar_gz(&archive_for_extract, &bin_for_extract)
    })
    .await
    .context("join Codex extract task")?;
    let _ = std::fs::remove_file(&tmp_archive);

    let size = match extract_res {
        Ok(sz) => sz,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_bin);
            return Err(e);
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    crate::prefix::replace_path(&tmp_bin, &final_bin)?;

    let bin_for_hash = final_bin.clone();
    let bin_sha = tokio::task::spawn_blocking(move || sha256_file_blocking(&bin_for_hash))
        .await
        .context("join Codex sha256 task")??;

    update_current_symlink(&versions_dir, &version)?;

    let meta = NativeCodexMeta {
        version: version.clone(),
        platform: target.to_string(),
        sha256: bin_sha.clone(),
        size,
    };
    crate::prefix::remove_path_any(&codex_meta_path(prefix))?;
    std::fs::write(
        codex_meta_path(prefix),
        serde_json::to_string_pretty(&meta)?,
    )
    .context("write Codex install metadata")?;
    let wrapper_path = write_codex_native_wrapper(prefix, target_pkg)?;

    on_log(format!("Codex CLI v{version} ready."));
    Ok(NativeCodexInstallResult {
        version,
        platform: target.to_string(),
        sha256: bin_sha,
        size,
        binary_path: final_bin.to_string_lossy().to_string(),
        wrapper_path: wrapper_path.to_string_lossy().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefix::DEFAULT_SAISOE_PKG;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    #[test]
    fn inspects_native_codex_status_and_writes_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();

        let st0 = inspect_native_codex_status(prefix);
        assert!(!st0.installed);

        let versions = codex_home_root(prefix).join("versions");
        std::fs::create_dir_all(&versions).unwrap();
        let bin = versions.join("0.180.0");
        std::fs::write(&bin, b"#!/bin/sh\necho codex-ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        update_current_symlink(&versions, "0.180.0").unwrap();
        let wrapper = write_codex_native_wrapper(prefix, DEFAULT_SAISOE_PKG).unwrap();
        let text = std::fs::read_to_string(&wrapper).unwrap();
        assert!(text.contains("CODEX_ELF="));
        assert!(text.contains("CODEX_HOME="));
        assert!(text.contains("unset LD_LIBRARY_PATH"));
        assert!(text.contains("exec \"$CODEX_ELF\" \"$@\""));
        assert!(text.contains("BASH_ENV"));
        assert!(text.contains("etc/shell-env.sh"));
        assert!(prefix.join("bin/saisoe/bash").exists());
        let shell_env = std::fs::read_to_string(prefix.join("etc/shell-env.sh")).unwrap();
        assert!(shell_env.contains("LD_LIBRARY_PATH"));
        assert!(shell_env.contains("$PREFIX/lib"));
        // Refresh rewrites our launcher (and the shell env file) on app update.
        std::fs::remove_file(prefix.join("etc/shell-env.sh")).unwrap();
        assert!(refresh_codex_native_wrapper(prefix, DEFAULT_SAISOE_PKG).unwrap());
        assert!(prefix.join("etc/shell-env.sh").exists());

        let st1 = inspect_native_codex_status(prefix);
        assert!(st1.installed);
        assert_eq!(st1.version.as_deref(), Some("0.180.0"));
    }

    #[tokio::test]
    async fn installs_official_codex_from_mock_server() {
        let payload = b"#!/bin/sh\necho mock-codex\n";
        let expected_bin_sha = hex::encode(Sha256::digest(payload));
        let mut tar_buf = Vec::new();
        {
            let gz = GzEncoder::new(&mut tar_buf, Compression::default());
            let mut builder = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    "codex-aarch64-unknown-linux-musl",
                    &payload[..],
                )
                .unwrap();
            let gz = builder.into_inner().unwrap();
            gz.finish().unwrap();
        }
        let archive_sha = hex::encode(Sha256::digest(&tar_buf));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let archive_bytes = tar_buf.clone();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                if req_str.starts_with("GET /latest ") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {base_url}/tag/rust-v0.180.0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else if req_str.contains(".sha256 ") {
                    let body = format!("{archive_sha}  codex-aarch64-unknown-linux-musl.tar.gz\n");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        archive_bytes.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(&archive_bytes).await.unwrap();
                }
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        // Leftovers from a failed previous update: tmp binary + archive
        // as non-empty directories, current as directory, multicall
        // bin/saisoe symlink. None may EEXIST the update.
        let versions = codex_home_root(tmp.path()).join("versions");
        std::fs::create_dir_all(versions.join("0.180.0.tmp/junk")).unwrap();
        std::fs::create_dir_all(versions.join("0.180.0.tar.gz.tmp/junk")).unwrap();
        std::fs::create_dir_all(codex_home_root(tmp.path()).join("current/junk")).unwrap();
        std::fs::create_dir_all(tmp.path().join("bin")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("libsaisoe_box.so", tmp.path().join("bin/saisoe")).unwrap();
        let mut logs = Vec::new();
        let res = install_official_codex_native(
            tmp.path(),
            DEFAULT_SAISOE_PKG,
            Some("aarch64-unknown-linux-musl"),
            Some(&format!("http://127.0.0.1:{port}")),
            |line| logs.push(line),
        )
        .await
        .unwrap();

        server.await.unwrap();
        assert_eq!(res.version, "0.180.0");
        assert_eq!(res.sha256, expected_bin_sha);
        assert!(Path::new(&res.wrapper_path).exists());
        assert!(inspect_native_codex_status(tmp.path()).installed);
        assert!(!logs.is_empty());
    }
}
