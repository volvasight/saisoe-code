//! Muse Code (Meta's `muse` CLI) native installer.
//!
//! Meta ships Muse Code as one statically linked binary per platform. The
//! public stable channel (`api.meta.ai/muse-code/channels/muse-stable`) names
//! the current build and its release manifest on `lookaside.facebook.com`;
//! the manifest lists each artifact with its download URL, size and SHA-256.
//! We download the `aarch64_linux` artifact directly (never Meta's launcher,
//! so there is no self-update path; `MUSE_NO_AUTO_UPDATE=1` is set anyway)
//! and verify size + SHA-256 against the manifest before installing.
//!
//! The binary is large (hundreds of MB). Whether the static Linux build runs
//! under Android bionic and whether its bubblewrap sandbox can be bypassed
//! with the official `--disable-sandbox` flag on a phone is not yet proven.

use crate::pkg::{bootstrap_prefix, ensure_dns_files};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

pub const MUSE_CHANNEL_URL: &str = "https://api.meta.ai/muse-code/channels/muse-stable";
pub const MUSE_ARTIFACT_KEY: &str = "aarch64_linux";
pub const MUSE_ARTIFACT_FILE: &str = "muse-aarch64-linux";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeMuseStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub sha256: Option<String>,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeMuseInstallResult {
    pub version: String,
    pub sha256: String,
    pub size: u64,
    pub binary_path: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MuseMeta {
    version: String,
    sha256: Option<String>,
}

fn muse_home_root(prefix: &Path) -> PathBuf {
    prefix.join("home/.local/share/muse")
}

fn meta_path(prefix: &Path) -> PathBuf {
    muse_home_root(prefix).join("saisoe-native.json")
}

fn read_meta(prefix: &Path) -> Option<MuseMeta> {
    std::fs::read_to_string(meta_path(prefix))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

pub fn inspect_native_muse_status(prefix: &Path) -> NativeMuseStatus {
    let meta = read_meta(prefix);
    let current = muse_home_root(prefix).join("current");
    NativeMuseStatus {
        installed: current.is_file() && prefix.join("bin/muse").is_file(),
        version: meta.as_ref().map(|m| m.version.clone()),
        sha256: meta.and_then(|m| m.sha256),
        wrapper_path: prefix.join("bin/muse").to_string_lossy().to_string(),
    }
}

/// Rewrites the launcher of an existing installation so app updates reach it
/// without reinstalling Muse Code. Launchers not written by SaIsoE Code are
/// left alone.
pub fn refresh_muse_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<bool> {
    let is_ours = std::fs::read_to_string(prefix.join("bin/muse"))
        .is_ok_and(|script| script.contains("[SaIsoE Code]"));
    if !is_ours {
        return Ok(false);
    }
    write_muse_native_wrapper(prefix, target_pkg)?;
    Ok(true)
}

pub fn write_muse_native_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
    let shebang = if prefix.to_string_lossy().starts_with("/data/") {
        format!("#!/data/data/{target_pkg}/files/usr/bin/sh")
    } else {
        "#!/bin/sh".to_string()
    };
    // The static binary runs directly (no glibc loader). LD_LIBRARY_PATH is
    // unset for the engine like the other glibc/static engines, and restored
    // for spawned shells through BASH_ENV/ENV (see prefix::SHELL_ENV_SCRIPT).
    // Session invocations get the official --disable-sandbox flag because
    // bubblewrap user namespaces/mounts are not available to Android apps,
    // plus 9router routing (--provider meta --base-url <daemon proxy>/v1)
    // when the daemon set SAISOE_MUSE_BASE_URL. Utility subcommands and
    // explicit user flags are left untouched.
    let prefix_snippet = crate::prefix::prefix_dir_snippet("..");
    let script = format!(
        "{shebang}\n\
         {prefix_snippet}\
         HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
         MUSE_ELF=\"$HOME_DIR/.local/share/muse/current\"\n\
         if [ ! -x \"$MUSE_ELF\" ]; then\n\
           echo \"[SaIsoE Code] Muse Code binary not found at $MUSE_ELF\"\n\
           echo \"Open Settings -> Engines -> Muse Code to install (large download).\"\n\
           exit 1\n\
         fi\n\
         unset LD_PRELOAD\n\
         unset LD_LIBRARY_PATH\n\
         export PREFIX=\"$PREFIX_DIR\"\n\
         export HOME=\"$HOME_DIR\"\n\
         export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
         export MUSE_NO_AUTO_UPDATE=\"${{MUSE_NO_AUTO_UPDATE:-1}}\"\n\
         # Android's app seccomp filter kills rseq/openat2 with SIGSYS\n\
         # instead of ENOSYS; ask glibc not to register rseq.\n\
         export GLIBC_TUNABLES=\"${{GLIBC_TUNABLES:+$GLIBC_TUNABLES:}}glibc.pthread.rseq=0\"\n\
         if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
           export SSL_CERT_FILE=\"${{SSL_CERT_FILE:-$PREFIX_DIR/etc/tls/cert.pem}}\"\n\
         fi\n\
         if [ -x \"$PREFIX_DIR/bin/saisoe/bash\" ]; then\n\
           export SHELL=\"$PREFIX_DIR/bin/saisoe/bash\"\n\
         fi\n\
         if [ -f \"$PREFIX_DIR/etc/shell-env.sh\" ]; then\n\
           export BASH_ENV=\"${{BASH_ENV:-$PREFIX_DIR/etc/shell-env.sh}}\"\n\
           export ENV=\"${{ENV:-$PREFIX_DIR/etc/shell-env.sh}}\"\n\
         fi\n\
         LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" 2>/dev/null || true\n\
         case \"${{1:-}}\" in\n\
           login|logout|auth|--version|-V|--help|-h|help|schema|export|sandbox|update|uninstall|version)\n\
             exec \"$MUSE_ELF\" \"$@\" ;;\n\
         esac\n\
         SAISOE_HAS_SANDBOX_FLAG=0\n\
         SAISOE_HAS_PROVIDER=0\n\
         for SAISOE_ARG in \"$@\"; do\n\
           case \"$SAISOE_ARG\" in\n\
             --disable-sandbox|--yolo) SAISOE_HAS_SANDBOX_FLAG=1 ;;\n\
             --provider|--provider=*|--base-url|--base-url=*) SAISOE_HAS_PROVIDER=1 ;;\n\
           esac\n\
         done\n\
         SAISOE_EXTRA=\"\"\n\
         if [ \"$SAISOE_HAS_SANDBOX_FLAG\" = \"0\" ]; then\n\
           SAISOE_EXTRA=\"--disable-sandbox\"\n\
         fi\n\
         if [ -n \"${{SAISOE_MUSE_BASE_URL:-}}\" ] && [ \"$SAISOE_HAS_PROVIDER\" = \"0\" ]; then\n\
           SAISOE_EXTRA=\"$SAISOE_EXTRA --provider meta --base-url $SAISOE_MUSE_BASE_URL\"\n\
         fi\n\
         case \"${{1:-}}\" in\n\
           exec|resume)\n\
             SAISOE_SUB=\"$1\"; shift\n\
             exec \"$MUSE_ELF\" \"$SAISOE_SUB\" $SAISOE_EXTRA \"$@\" ;;\n\
           *)\n\
             exec \"$MUSE_ELF\" $SAISOE_EXTRA \"$@\" ;;\n\
         esac\n"
    );
    crate::prefix::write_shell_env_script(prefix)?;
    let bin_wrapper = prefix.join("bin/muse");
    write_exec_file(&bin_wrapper, &script)?;
    let local_wrapper = prefix.join("home/.local/bin/muse");
    let prefix_snippet = crate::prefix::prefix_dir_snippet("../../..");
    let local_script = format!(
        "{shebang}\n\
         {prefix_snippet}\
         if [ -x \"$PREFIX_DIR/bin/muse\" ]; then\n\
           exec \"$PREFIX_DIR/bin/muse\" \"$@\"\n\
         fi\n\
         echo \"[SaIsoE Code] $PREFIX_DIR/bin/muse not found.\"\n\
         exit 1\n"
    );
    write_exec_file(&local_wrapper, &local_script)?;
    Ok(bin_wrapper)
}

fn write_exec_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        crate::prefix::ensure_dir(parent)?;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuseArtifact {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_build_version(v: &str) -> bool {
    // e.g. 1.5.5-R11585.1
    !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Picks the aarch64_linux artifact out of a release manifest. Field names
/// are read defensively (`checksum` or `sha256`, `url` or `download_url`);
/// when no URL is listed it is built from Meta's download endpoint pattern.
pub fn parse_muse_manifest(manifest: &Value, version: &str) -> Result<MuseArtifact> {
    if let Some(algo) = manifest.get("checksum_algorithm").and_then(Value::as_str) {
        if !algo.eq_ignore_ascii_case("sha256") {
            return Err(anyhow!(
                "unsupported Muse manifest checksum algorithm: {algo}"
            ));
        }
    }
    let artifact = manifest
        .pointer(&format!("/artifacts/{MUSE_ARTIFACT_KEY}"))
        .ok_or_else(|| anyhow!("Muse manifest has no {MUSE_ARTIFACT_KEY} artifact"))?;
    let sha256 = artifact
        .get("checksum")
        .or_else(|| artifact.get("sha256"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches("sha256:").to_ascii_lowercase())
        .filter(|s| is_hex_sha256(s))
        .ok_or_else(|| anyhow!("Muse manifest artifact has no valid sha256"))?;
    let size = artifact.get("size").and_then(Value::as_u64);
    let url = artifact
        .get("url")
        .or_else(|| artifact.get("download_url"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|u| u.starts_with("https://lookaside.facebook.com/"))
        .unwrap_or_else(|| {
            format!(
                "https://lookaside.facebook.com/lookaside/muse/download/?channel=muse&version={version}&file={MUSE_ARTIFACT_FILE}"
            )
        });
    Ok(MuseArtifact {
        version: version.to_string(),
        url,
        sha256,
        size,
    })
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
    let root = versions_dir
        .parent()
        .ok_or_else(|| anyhow!("invalid Muse versions dir"))?;
    let current = root.join("current");
    let tmp_link = root.join(".current.tmp");
    crate::prefix::remove_path_any(&tmp_link)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(versions_dir.join(version), &tmp_link)?;
    #[cfg(not(unix))]
    std::fs::copy(versions_dir.join(version), &tmp_link)?;
    crate::prefix::replace_path(&tmp_link, &current)?;
    Ok(())
}

/// True when `path` already holds the exact manifest artifact (size +
/// SHA-256). A completed download from a failed attempt is reused
/// instead of downloading hundreds of MB again.
fn set_exec(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn cached_artifact_valid(path: &Path, artifact: &MuseArtifact) -> bool {
    let Ok(md) = std::fs::metadata(path) else {
        return false;
    };
    if !md.is_file() || md.len() == 0 {
        return false;
    }
    if let Some(size) = artifact.size {
        if md.len() != size {
            return false;
        }
    }
    sha256_file_blocking(path).is_ok_and(|sha| sha == artifact.sha256)
}

pub async fn install_official_muse_native<F>(
    prefix: &Path,
    target_pkg: &str,
    channel_url_override: Option<&str>,
    mut on_log: F,
) -> Result<NativeMuseInstallResult>
where
    F: FnMut(String) + Send,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;
    let channel_url = channel_url_override.unwrap_or(MUSE_CHANNEL_URL);
    let http = reqwest::Client::builder()
        .user_agent(concat!(
            "saisoe-box/",
            env!("CARGO_PKG_VERSION"),
            " (Android ARM64)"
        ))
        .build()
        .unwrap_or_default();

    on_log("Checking Muse Code stable channel...".into());
    let channel: Value = http
        .get(channel_url)
        .send()
        .await
        .with_context(|| format!("GET {channel_url}"))?
        .error_for_status()
        .context("Muse channel HTTP error")?
        .json()
        .await
        .context("Muse channel response is not JSON")?;
    let version = channel
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| valid_build_version(v))
        .ok_or_else(|| anyhow!("Muse channel response has no valid version"))?
        .to_string();
    let manifest_url = channel
        .get("manifest_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|u| {
            u.starts_with("https://lookaside.facebook.com/")
                || channel_url_override.is_some()
        })
        .unwrap_or_else(|| {
            format!(
                "https://lookaside.facebook.com/lookaside/muse/download/?channel=muse&version={version}&file=manifest.json"
            )
        });
    on_log(format!("Latest Muse Code version: {version}"));

    let manifest: Value = http
        .get(&manifest_url)
        .send()
        .await
        .with_context(|| format!("GET {manifest_url}"))?
        .error_for_status()
        .context("Muse manifest HTTP error")?
        .json()
        .await
        .context("Muse manifest is not JSON")?;
    let artifact = parse_muse_manifest(&manifest, &version)?;

    let root = muse_home_root(prefix);
    let versions_dir = root.join("versions");
    crate::prefix::ensure_dir(&versions_dir)?;
    let final_bin = versions_dir.join(&version);
    let tmp_bin = versions_dir.join(format!("{version}.tmp"));

    // Reuse a valid artifact already on disk (finished download from a
    // failed attempt, or an existing install of the same version):
    // never re-download hundreds of MB that already verify.
    let downloaded: u64;
    if cached_artifact_valid(&final_bin, &artifact) {
        on_log(format!(
            "Muse Code {version} artifact already downloaded and verified, reusing it."
        ));
        downloaded = std::fs::metadata(&final_bin).map(|m| m.len()).unwrap_or(0);
    } else if cached_artifact_valid(&tmp_bin, &artifact) {
        on_log(format!(
            "Reusing completed Muse Code {version} download from the previous attempt."
        ));
        downloaded = std::fs::metadata(&tmp_bin).map(|m| m.len()).unwrap_or(0);
        set_exec(&tmp_bin)?;
        crate::prefix::replace_path(&tmp_bin, &final_bin)?;
    } else {
        if let Some(size) = artifact.size {
            on_log(format!(
                "Downloading Muse Code {version} ({:.0} MB, large download)...",
                size as f64 / 1_000_000.0
            ));
        } else {
            on_log(format!(
                "Downloading Muse Code {version} (large download, hundreds of MB)..."
            ));
        }
        // Resume a partial download with Range when the server allows;
        // a 200 answer restarts from zero.
        let existing = std::fs::metadata(&tmp_bin)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .filter(|&len| len > 0 && artifact.size.is_none_or(|size| len < size))
            .unwrap_or(0);
        let mut req = http.get(&artifact.url);
        if existing > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={existing}-"));
        }
        let mut resp = req
            .send()
            .await
            .with_context(|| format!("GET {}", artifact.url))?
            .error_for_status()
            .context("Muse Code download HTTP error")?;
        let resume = existing > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let mut file = if resume {
            on_log(format!(
                "Resuming download at {} MB...",
                existing / 1_000_000
            ));
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(&tmp_bin)
                .await?
        } else {
            crate::prefix::remove_path_any(&tmp_bin)?;
            tokio::fs::File::create(&tmp_bin).await?
        };
        let mut total: u64 = if resume { existing } else { 0 };
        let mut last_logged_mb: u64 = total / 50_000_000;
        while let Some(chunk) = resp
            .chunk()
            .await
            .context("Muse Code download interrupted")?
        {
            file.write_all(&chunk).await?;
            total += chunk.len() as u64;
            let mb = total / 50_000_000;
            if mb > last_logged_mb {
                last_logged_mb = mb;
                on_log(format!("Downloaded {} MB...", total / 1_000_000));
            }
        }
        file.flush().await?;
        drop(file);
        downloaded = total;

        if let Some(expected) = artifact.size {
            if downloaded != expected {
                // Keep a short partial for Range resume; an oversized
                // file can never verify, drop it.
                if downloaded > expected {
                    let _ = std::fs::remove_file(&tmp_bin);
                }
                return Err(anyhow!(
                    "Muse artifact size mismatch: expected {expected}, got {downloaded}; retry to resume"
                ));
            }
        }
        let actual_sha = sha256_file_blocking(&tmp_bin)?;
        if actual_sha != artifact.sha256 {
            let _ = std::fs::remove_file(&tmp_bin);
            return Err(anyhow!(
                "Muse artifact checksum mismatch (expected {}, got {actual_sha})",
                artifact.sha256
            ));
        }
        set_exec(&tmp_bin)?;
        crate::prefix::replace_path(&tmp_bin, &final_bin)?;
    }
    update_current_symlink(&versions_dir, &version).context("link Muse current version")?;
    let meta = MuseMeta {
        version: version.clone(),
        sha256: Some(artifact.sha256.clone()),
    };
    crate::prefix::remove_path_any(&meta_path(prefix))?;
    std::fs::write(meta_path(prefix), serde_json::to_string_pretty(&meta)?)
        .context("write Muse install metadata")?;
    let wrapper = write_muse_native_wrapper(prefix, target_pkg).context("write Muse wrapper")?;
    on_log(format!("Muse Code {version} installed and verified."));
    Ok(NativeMuseInstallResult {
        version,
        sha256: artifact.sha256,
        size: downloaded,
        binary_path: final_bin.to_string_lossy().to_string(),
        wrapper_path: wrapper.to_string_lossy().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_manifest_artifact() {
        let manifest = json!({
            "checksum_algorithm": "sha256",
            "artifacts": {
                "aarch64_linux": {
                    "url": "https://lookaside.facebook.com/lookaside/muse/download/?channel=muse&version=1.5.5-R1&file=muse-aarch64-linux",
                    "checksum": "a".repeat(64),
                    "size": 478_000_000u64
                },
                "x86_linux": { "checksum": "b".repeat(64), "size": 1 }
            }
        });
        let artifact = parse_muse_manifest(&manifest, "1.5.5-R1").unwrap();
        assert_eq!(artifact.sha256, "a".repeat(64));
        assert_eq!(artifact.size, Some(478_000_000));
        assert!(artifact.url.contains("file=muse-aarch64-linux"));

        // Missing URL falls back to Meta's download pattern; bad checksum fails.
        let manifest = json!({
            "artifacts": { "aarch64_linux": { "sha256": "c".repeat(64) } }
        });
        let artifact = parse_muse_manifest(&manifest, "1.5.5-R1").unwrap();
        assert!(artifact.url.contains("version=1.5.5-R1"));
        let bad = json!({ "artifacts": { "aarch64_linux": { "checksum": "nope" } } });
        assert!(parse_muse_manifest(&bad, "1.5.5-R1").is_err());
    }

    #[test]
    fn wrapper_injects_routing_and_sandbox_flag() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let muse_dir = muse_home_root(prefix);
        std::fs::create_dir_all(&muse_dir).unwrap();
        let fake = muse_dir.join("current");
        std::fs::write(&fake, "#!/bin/sh\necho \"ARGS:$@\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let wrapper = write_muse_native_wrapper(prefix, "id.volvasight.saisoecode").unwrap();
        let text = std::fs::read_to_string(&wrapper).unwrap();
        assert!(text.contains("unset LD_LIBRARY_PATH"));
        assert!(text.contains("BASH_ENV"));
        assert!(prefix.join("bin/saisoe/bash").exists());
        assert!(text.contains("MUSE_NO_AUTO_UPDATE"));
        assert!(prefix.join("etc/shell-env.sh").exists());

        let run = |args: &[&str], base: Option<&str>| {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg(&wrapper)
                .args(args)
                .env("PREFIX", prefix)
                .env("HOME", prefix.join("home"));
            match base {
                Some(b) => {
                    cmd.env("SAISOE_MUSE_BASE_URL", b);
                }
                None => {
                    cmd.env_remove("SAISOE_MUSE_BASE_URL");
                }
            }
            String::from_utf8(cmd.output().unwrap().stdout)
                .unwrap()
                .trim()
                .to_string()
        };
        assert_eq!(
            run(&["exec", "--json", "hi"], Some("http://127.0.0.1:45207/proxy/v1")),
            "ARGS:exec --disable-sandbox --provider meta --base-url http://127.0.0.1:45207/proxy/v1 --json hi"
        );
        assert_eq!(run(&["--version"], Some("http://x/v1")), "ARGS:--version");
        assert_eq!(run(&["exec", "--yolo", "hi"], None), "ARGS:exec --yolo hi");
        assert_eq!(run(&[], None), "ARGS:--disable-sandbox");
    }
    #[test]
    fn cached_artifact_and_leftover_dirs_do_not_block_install() {
        let tmp = tempfile::tempdir().unwrap();
        let root = muse_home_root(tmp.path());
        let versions = root.join("versions");
        std::fs::create_dir_all(&versions).unwrap();
        let payload = b"fake-muse-binary";
        let artifact = MuseArtifact {
            version: "1.5.5".into(),
            url: "https://lookaside.facebook.com/x".into(),
            sha256: hex::encode(Sha256::digest(payload)),
            size: Some(payload.len() as u64),
        };
        // Completed download from a failed attempt verifies for reuse;
        // garbage and directories do not.
        let tmp_bin = versions.join("1.5.5.tmp");
        std::fs::write(&tmp_bin, payload).unwrap();
        assert!(cached_artifact_valid(&tmp_bin, &artifact));
        std::fs::write(&tmp_bin, b"garbage!!").unwrap();
        assert!(!cached_artifact_valid(&tmp_bin, &artifact));
        std::fs::write(&tmp_bin, payload).unwrap();

        // Leftover non-empty directories where final_bin and `current`
        // belong (the v1.4.17 EEXIST) are replaced, not fatal.
        let final_bin = versions.join("1.5.5");
        std::fs::create_dir_all(final_bin.join("junk")).unwrap();
        crate::prefix::replace_path(&tmp_bin, &final_bin).unwrap();
        assert_eq!(std::fs::read(&final_bin).unwrap(), payload);
        std::fs::create_dir_all(root.join("current/junk")).unwrap();
        update_current_symlink(&versions, "1.5.5").unwrap();
        assert_eq!(std::fs::read(root.join("current")).unwrap(), payload);

        // A leftover file where a directory belongs is cleared too.
        let blocked = root.join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        crate::prefix::ensure_dir(&blocked).unwrap();
        assert!(blocked.is_dir());
    }
}
