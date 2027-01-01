use crate::pkg::{bootstrap_prefix, ensure_dns_files};
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use tar::Archive;
use tokio::io::AsyncWriteExt;

pub const AGY_UPDATER_BASE: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeAgyStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub sha512: Option<String>,
    pub platform: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeAgyInstallResult {
    pub version: String,
    pub platform: String,
    pub sha512: String,
    pub size: u64,
    pub binary_path: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NativeAgyMeta {
    version: String,
    platform: String,
    sha512: String,
    size: u64,
}

pub fn detect_agy_platform() -> &'static str {
    #[cfg(target_os = "android")]
    {
        return "android_arm64";
    }
    #[cfg(all(not(target_os = "android"), target_arch = "x86_64"))]
    {
        return "linux_amd64";
    }
    #[cfg(all(not(target_os = "android"), target_arch = "aarch64"))]
    {
        return "linux_arm64";
    }
    #[allow(unreachable_code)]
    "android_arm64"
}

fn agy_home_root(prefix: &Path) -> PathBuf {
    prefix.join("home/.local/share/agy")
}

fn agy_meta_path(prefix: &Path) -> PathBuf {
    agy_home_root(prefix).join("saisoe-native.json")
}

pub fn inspect_native_agy_status(prefix: &Path) -> NativeAgyStatus {
    let current_link = agy_home_root(prefix).join("current");
    let wrapper = prefix.join("bin/agy");
    let local_wrapper = prefix.join("home/.local/bin/agy");
    let current_exists = std::fs::canonicalize(&current_link)
        .map(|p| p.is_file())
        .unwrap_or(false)
        || current_link.is_file();
    let installed = current_exists && (wrapper.exists() || local_wrapper.exists());

    let meta: Option<NativeAgyMeta> = std::fs::read_to_string(agy_meta_path(prefix))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let version = meta.as_ref().map(|m| m.version.clone()).or_else(|| {
        std::fs::read_link(&current_link)
            .ok()
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().to_string()))
    });
    let sha512 = meta.map(|m| m.sha512);

    NativeAgyStatus {
        installed,
        version,
        sha512,
        platform: detect_agy_platform().to_string(),
        wrapper_path: wrapper.to_string_lossy().to_string(),
    }
}

pub fn write_agy_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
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
         AGY_ELF=\"$HOME_DIR/.local/share/agy/current\"\n\
         if [ ! -x \"$AGY_ELF\" ]; then\n\
           echo \"[SaIsoE Code] Official AGY CLI binary not found at $AGY_ELF\"\n\
           echo \"Open Settings -> Engines -> AGY CLI to install.\"\n\
           exit 1\n\
         fi\n\
         unset LD_PRELOAD\n\
         export PREFIX=\"$PREFIX_DIR\"\n\
         export HOME=\"$HOME_DIR\"\n\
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
         LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" 2>/dev/null || true\n\
         exec \"$AGY_ELF\" \"$@\"\n"
    );

    let bin_wrapper = prefix.join("bin/agy");
    if let Some(parent) = bin_wrapper.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    write_exec_file(&bin_wrapper, &script)?;

    let local_wrapper = prefix.join("home/.local/bin/agy");
    if let Some(parent) = local_wrapper.parent() {
        crate::prefix::ensure_dir(parent)?;
    }
    let prefix_snippet = crate::prefix::prefix_dir_snippet("../../..");
    let local_script = format!(
        "{shebang}\n\
         {prefix_snippet}\
         if [ -x \"$PREFIX_DIR/bin/agy\" ]; then\n\
           exec \"$PREFIX_DIR/bin/agy\" \"$@\"\n\
         fi\n\
         echo \"[SaIsoE Code] $PREFIX_DIR/bin/agy not found.\"\n\
         exit 1\n"
    );
    write_exec_file(&local_wrapper, &local_script)?;
    crate::prefix::write_shell_env_script(prefix)?;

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

fn is_hex_sha512(s: &str) -> bool {
    s.len() == 128 && s.bytes().all(|b| b.is_ascii_hexdigit())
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

fn extract_agy_tar_gz(archive_path: &Path, dest_bin: &Path) -> Result<u64> {
    let file = std::fs::File::open(archive_path)
        .with_context(|| format!("open {}", archive_path.display()))?;
    let gz = GzDecoder::new(BufReader::with_capacity(64 * 1024, file));
    let mut archive = Archive::new(gz);

    let fallback_path = dest_bin.with_extension("fallback.tmp");
    crate::prefix::remove_path_any(dest_bin)
        .with_context(|| format!("clear leftover {}", dest_bin.display()))?;
    crate::prefix::remove_path_any(&fallback_path)
        .with_context(|| format!("clear leftover {}", fallback_path.display()))?;
    let mut found_exact = false;
    let mut exact_size = 0u64;
    let mut found_fallback = false;
    let mut fallback_size = 0u64;

    for entry in archive.entries().context("read AGY tar.gz entries")? {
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
        if file_name == "antigravity" || file_name == "agy" {
            let sz = entry.unpack(dest_bin).context("unpack AGY binary")?;
            let _ = sz;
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
    Err(anyhow!("AGY archive contained no executable file"))
}

pub async fn install_official_agy_native<F>(
    prefix: &Path,
    target_pkg: &str,
    platform_override: Option<&str>,
    base_url_override: Option<&str>,
    mut on_log: F,
) -> Result<NativeAgyInstallResult>
where
    F: FnMut(String) + Send,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;

    let platform = platform_override.unwrap_or(detect_agy_platform());
    let base = base_url_override
        .unwrap_or(AGY_UPDATER_BASE)
        .trim_end_matches('/');

    let http = reqwest::Client::builder()
        .user_agent("saisoe-box/0.7.0 (Android ARM64)")
        .build()
        .unwrap_or_default();

    let manifest_url = format!("{base}/manifests/{platform}.json");
    on_log(format!("Checking AGY CLI manifest ({platform})..."));
    let manifest: serde_json::Value = http
        .get(&manifest_url)
        .send()
        .await
        .with_context(|| format!("GET {manifest_url}"))?
        .error_for_status()
        .context("AGY manifest HTTP error")?
        .json()
        .await
        .context("parse AGY manifest JSON")?;

    let version = manifest
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
        .ok_or_else(|| anyhow!("missing or invalid version in AGY manifest"))?
        .to_string();

    let raw_url = manifest
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("missing download url in AGY manifest"))?;
    let download_url = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        raw_url.to_string()
    } else {
        format!("{base}/{}", raw_url.trim_start_matches('/'))
    };

    let expected_sha512 = manifest
        .get("sha512")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !is_hex_sha512(&expected_sha512) {
        return Err(anyhow!(
            "invalid sha512 checksum in AGY manifest for {platform}"
        ));
    }

    on_log(format!("Latest AGY CLI version: {version}"));

    let root = agy_home_root(prefix);
    let versions_dir = root.join("versions");
    crate::prefix::ensure_dir(&versions_dir)?;
    let final_bin = versions_dir.join(&version);
    let tmp_archive = versions_dir.join(format!("{version}.tar.gz.tmp"));
    let tmp_bin = versions_dir.join(format!("{version}.tmp"));

    on_log(format!("Downloading AGY CLI ({platform})..."));
    let mut resp = http
        .get(&download_url)
        .send()
        .await
        .with_context(|| format!("GET {download_url}"))?
        .error_for_status()
        .context("AGY archive download HTTP error")?;

    let total = resp.content_length().unwrap_or(0);
    crate::prefix::remove_path_any(&tmp_archive)
        .with_context(|| format!("clear leftover {}", tmp_archive.display()))?;
    let mut file = tokio::fs::File::create(&tmp_archive)
        .await
        .with_context(|| format!("create {}", tmp_archive.display()))?;
    let mut hasher = Sha512::new();
    let mut downloaded: u64 = 0;
    let step: u64 = 5 * 1024 * 1024;
    let mut next_log = step;

    while let Some(chunk) = resp.chunk().await.context("read AGY download stream")? {
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if downloaded >= next_log {
            if total > 0 {
                let pct = (downloaded * 100) / total;
                on_log(format!(
                    "Downloading AGY CLI: {} MB / {} MB ({pct}%)",
                    downloaded / (1024 * 1024),
                    total / (1024 * 1024)
                ));
            } else {
                on_log(format!(
                    "Downloading AGY CLI: {} MB downloaded",
                    downloaded / (1024 * 1024)
                ));
            }
            next_log = downloaded + step;
        }
    }
    file.flush().await?;
    drop(file);

    let got_sha512 = hex::encode(hasher.finalize());
    if got_sha512 != expected_sha512 {
        let _ = std::fs::remove_file(&tmp_archive);
        return Err(anyhow!(
            "AGY CLI SHA-512 mismatch: expected {expected_sha512}, got {got_sha512}"
        ));
    }

    on_log("Verified AGY CLI SHA-512. Extracting binary...".to_string());
    let archive_for_extract = tmp_archive.clone();
    let bin_for_extract = tmp_bin.clone();
    let extract_res = tokio::task::spawn_blocking(move || {
        extract_agy_tar_gz(&archive_for_extract, &bin_for_extract)
    })
    .await
    .context("join AGY extract task")?;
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
    update_current_symlink(&versions_dir, &version)?;

    let meta = NativeAgyMeta {
        version: version.clone(),
        platform: platform.to_string(),
        sha512: expected_sha512.clone(),
        size,
    };
    crate::prefix::remove_path_any(&agy_meta_path(prefix))?;
    std::fs::write(agy_meta_path(prefix), serde_json::to_string_pretty(&meta)?)
        .context("write AGY install metadata")?;
    let wrapper_path = write_agy_native_wrapper(prefix, target_pkg)?;

    on_log(format!("AGY CLI v{version} ready."));
    Ok(NativeAgyInstallResult {
        version,
        platform: platform.to_string(),
        sha512: expected_sha512,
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
    fn inspects_native_agy_status_and_writes_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();

        let st0 = inspect_native_agy_status(prefix);
        assert!(!st0.installed);

        let versions = agy_home_root(prefix).join("versions");
        std::fs::create_dir_all(&versions).unwrap();
        let bin = versions.join("1.6.4");
        std::fs::write(&bin, b"#!/bin/sh\necho agy-ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        update_current_symlink(&versions, "1.6.4").unwrap();
        let wrapper = write_agy_native_wrapper(prefix, DEFAULT_SAISOE_PKG).unwrap();
        let text = std::fs::read_to_string(&wrapper).unwrap();
        assert!(text.contains("AGY_ELF="));
        assert!(text.contains("unset LD_PRELOAD"));
        assert!(text.contains("exec \"$AGY_ELF\" \"$@\""));

        let st1 = inspect_native_agy_status(prefix);
        assert!(st1.installed);
        assert_eq!(st1.version.as_deref(), Some("1.6.4"));
    }

    #[tokio::test]
    async fn installs_and_verifies_official_agy_from_mock_server() {
        let mut tar_buf = Vec::new();
        {
            let gz = GzEncoder::new(&mut tar_buf, Compression::default());
            let mut builder = tar::Builder::new(gz);
            let payload = b"#!/bin/sh\necho mock-agy\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "antigravity", &payload[..])
                .unwrap();
            let gz = builder.into_inner().unwrap();
            gz.finish().unwrap();
        }
        let sha512 = hex::encode(Sha512::digest(&tar_buf));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let manifest_body = serde_json::json!({
            "version": "1.6.4",
            "url": format!("{base_url}/cli.tar.gz"),
            "sha512": sha512,
        })
        .to_string();

        let archive_bytes = tar_buf.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                if req_str.starts_with("GET /manifests/") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        manifest_body.len(),
                        manifest_body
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
        let mut logs = Vec::new();
        let res = install_official_agy_native(
            tmp.path(),
            DEFAULT_SAISOE_PKG,
            Some("linux_amd64"),
            Some(&base_url),
            |line| logs.push(line),
        )
        .await
        .unwrap();

        server.await.unwrap();
        assert_eq!(res.version, "1.6.4");
        assert_eq!(res.sha512, sha512);
        assert!(Path::new(&res.wrapper_path).exists());
        assert!(inspect_native_agy_status(tmp.path()).installed);
        assert!(!logs.is_empty());
    }
}
