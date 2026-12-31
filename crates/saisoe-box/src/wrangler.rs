//! Wrangler (Cloudflare Workers CLI) support.
//!
//! Wrangler itself is JavaScript and runs on the prefix Node.js, but its
//! native helpers do not run on Android bionic out of the box:
//! - `workerd` (`@cloudflare/workerd-linux-arm64`, ~150 MB unpacked) is a
//!   glibc aarch64 binary. It also bundles tcmalloc, which assumes a
//!   48-bit virtual address space; many Android kernels expose 39-bit VA,
//!   so stock workerd may crash on-device even through the glibc loader.
//!   `wrangler dev` is therefore best-effort, not promised.
//! - `esbuild` (`@esbuild/linux-arm64`) is a glibc aarch64 binary used by
//!   `wrangler deploy` bundling.
//!
//! Install path: Termux packages for node/npm/glibc, then
//! `npm install -g --allow-scripts=esbuild,workerd wrangler@^4` into the
//! prefix (npm 12 blocks dependency postinstall scripts unless approved;
//! global installs approve per command, only these two), then wrappers that
//! run workerd/esbuild through the prefix glibc loader
//! (`$PREFIX/glibc/lib/ld-linux-aarch64.so.1`, same pattern as the native
//! Claude wrapper) and point wrangler at them via the documented
//! `MINIFLARE_WORKERD_PATH` / `ESBUILD_BINARY_PATH` environment variables.

use crate::pkg::PkgManager;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, BufReader};

pub const WRANGLER_DESCRIPTION: &str =
    "Cloudflare Workers CLI via npm (deploy; workerd dev best-effort on Android)";

const WORKERD_CANDIDATES: &[&str] = &[
    "lib/node_modules/@cloudflare/workerd-linux-arm64/bin/workerd",
    "lib/node_modules/wrangler/node_modules/@cloudflare/workerd-linux-arm64/bin/workerd",
    "lib/node_modules/miniflare/node_modules/@cloudflare/workerd-linux-arm64/bin/workerd",
];

const ESBUILD_CANDIDATES: &[&str] = &[
    "lib/node_modules/@esbuild/linux-arm64/bin/esbuild",
    "lib/node_modules/wrangler/node_modules/@esbuild/linux-arm64/bin/esbuild",
    "lib/node_modules/esbuild/node_modules/@esbuild/linux-arm64/bin/esbuild",
];

const WRANGLER_JS_CANDIDATES: &[&str] = &[
    "lib/node_modules/wrangler/bin/wrangler.js",
    "lib/node_modules/wrangler/wrangler-dist/cli.js",
];

#[derive(Debug, Clone)]
pub struct WranglerInfo {
    pub version: Option<String>,
    pub workerd_rel: String,
    pub esbuild_rel: String,
}

/// Version from `$PREFIX/lib/node_modules/wrangler/package.json`, if present.
pub fn installed_wrangler_version(prefix: &Path) -> Option<String> {
    let text =
        std::fs::read_to_string(prefix.join("lib/node_modules/wrangler/package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("version")?
        .as_str()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

fn find_nonempty(prefix: &Path, candidates: &[&str], what: &str) -> Result<String> {
    let mut saw_zero = false;
    for rel in candidates {
        match std::fs::metadata(prefix.join(rel)) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => return Ok(rel.to_string()),
            Ok(meta) if meta.is_file() => saw_zero = true,
            _ => {}
        }
    }
    if saw_zero {
        Err(anyhow!(
            "{what} binary exists but is 0 bytes; the npm install was truncated, reinstall wrangler"
        ))
    } else {
        Err(anyhow!(
            "{what} binary not found under the prefix after npm install (looked in: {})",
            candidates.join(", ")
        ))
    }
}

fn write_exec(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn glibc_wrapper_script(rel_binary: &str) -> String {
    let snippet = crate::prefix::prefix_dir_snippet("..");
    format!(
        "#!/system/bin/sh\n\
         # [SaIsoE Code] Run a glibc aarch64 binary through the prefix loader.\n\
         {snippet}\
         unset LD_LIBRARY_PATH\n\
         unset LD_PRELOAD\n\
         if [ -x \"$PREFIX_DIR/glibc/lib/ld-linux-aarch64.so.1\" ]; then\n\
         \x20 exec \"$PREFIX_DIR/glibc/lib/ld-linux-aarch64.so.1\" --library-path \"$PREFIX_DIR/glibc/lib\" \"$PREFIX_DIR/{rel_binary}\" \"$@\"\n\
         elif [ -x \"/lib64/ld-linux-x86-64.so.2\" ]; then\n\
         \x20 exec \"/lib64/ld-linux-x86-64.so.2\" --library-path \"/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu\" \"$PREFIX_DIR/{rel_binary}\" \"$@\"\n\
         else\n\
         \x20 echo \"[SaIsoE Code] glibc loader not installed; install the glibc package in Settings -> Packages\" >&2\n\
         \x20 exit 1\n\
         fi\n"
    )
}

/// Locate the npm-installed wrangler/workerd/esbuild payloads, verify none
/// of them is a 0-byte stub, and (re)write the bin wrappers.
pub fn write_wrangler_wrappers(prefix: &Path) -> Result<WranglerInfo> {
    let wrangler_js = find_nonempty(prefix, WRANGLER_JS_CANDIDATES, "wrangler")?;
    let workerd_rel = find_nonempty(prefix, WORKERD_CANDIDATES, "workerd")?;
    let esbuild_rel = find_nonempty(prefix, ESBUILD_CANDIDATES, "esbuild")?;

    write_exec(
        &prefix.join("bin/saisoe-workerd"),
        &glibc_wrapper_script(&workerd_rel),
    )?;
    write_exec(
        &prefix.join("bin/saisoe-esbuild"),
        &glibc_wrapper_script(&esbuild_rel),
    )?;

    let snippet = crate::prefix::prefix_dir_snippet("..");
    let script = format!(
        "#!/system/bin/sh\n\
         # [SaIsoE Code] Wrangler on prefix Node; native helpers via glibc wrappers.\n\
         {snippet}\
         export PREFIX=\"${{PREFIX:-$PREFIX_DIR}}\"\n\
         export HOME=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
         export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
         export PATH=\"$PREFIX_DIR/bin:$PATH\"\n\
         case \":${{LD_LIBRARY_PATH:-}}:\" in\n\
         \x20 *\":$PREFIX_DIR/lib:\"*) ;;\n\
         \x20 *) export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\" ;;\n\
         esac\n\
         if [ -r \"$PREFIX_DIR/etc/tls/openssl.cnf\" ]; then export OPENSSL_CONF=\"$PREFIX_DIR/etc/tls/openssl.cnf\"; elif [ -z \"${{OPENSSL_CONF:-}}\" ] || [ ! -r \"${{OPENSSL_CONF:-}}\" ]; then export OPENSSL_CONF=/dev/null; fi\n\
         if [ -r \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\"; fi\n\
         export MINIFLARE_WORKERD_PATH=\"${{MINIFLARE_WORKERD_PATH:-$PREFIX_DIR/bin/saisoe-workerd}}\"\n\
         export ESBUILD_BINARY_PATH=\"${{ESBUILD_BINARY_PATH:-$PREFIX_DIR/bin/saisoe-esbuild}}\"\n\
         exec \"$PREFIX_DIR/bin/node\" \"$PREFIX_DIR/{wrangler_js}\" \"$@\"\n"
    );
    write_exec(&prefix.join("bin/wrangler"), &script)?;

    Ok(WranglerInfo {
        version: installed_wrangler_version(prefix),
        workerd_rel,
        esbuild_rel,
    })
}

/// Full install: Termux deps (node via npm's alternative, glibc loader,
/// CA bundle), `npm install -g wrangler@^4`, then wrappers. Every failure
/// is a clear error; a truncated payload never counts as installed.
pub async fn install_wrangler<F>(
    prefix: &Path,
    target_pkg: &str,
    repo_url: Option<String>,
    mut on_log: F,
) -> Result<WranglerInfo>
where
    F: FnMut(String) + Send,
{
    let mgr = PkgManager::new(prefix.to_path_buf(), target_pkg.to_string(), repo_url);
    on_log("Installing wrangler dependencies (npm, glibc, ca-certificates)...".to_string());
    mgr.install(
        &[
            "npm".to_string(),
            "glibc".to_string(),
            "ca-certificates".to_string(),
        ],
        |line| on_log(line),
    )
    .await
    .context("install wrangler dependencies")?;

    for tool in ["node", "npm"] {
        let path = prefix.join("bin").join(tool);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.len() > 0 => {}
            Ok(_) => {
                return Err(anyhow!(
                    "{tool} is 0 bytes at {}; reinstall nodejs-lts/npm in Settings -> Packages",
                    path.display()
                ))
            }
            Err(_) => {
                return Err(anyhow!(
                    "{tool} not found at {} after dependency install",
                    path.display()
                ))
            }
        }
    }
    if !prefix.join("glibc/lib/ld-linux-aarch64.so.1").exists()
        && !Path::new("/lib64/ld-linux-x86-64.so.2").exists()
    {
        return Err(anyhow!(
            "glibc loader missing at {}; install the glibc package first",
            prefix.join("glibc/lib/ld-linux-aarch64.so.1").display()
        ));
    }

    on_log(
        "Running npm install -g --allow-scripts=esbuild,workerd wrangler@^4          (workerd alone is ~150 MB)..."
            .to_string(),
    );
    let shell: PathBuf = {
        let bash = prefix.join("bin/bash");
        if bash.exists() {
            bash
        } else {
            PathBuf::from("/system/bin/sh")
        }
    };
    let mut cmd = tokio::process::Command::new(&shell);
    cmd.arg("-lc")
        .arg("npm install -g --no-audit --no-fund --allow-scripts=esbuild,workerd,@cloudflare/workerd-linux-arm64 wrangler@^4")
        .env("PREFIX", prefix)
        .env("HOME", prefix.join("home"))
        .env("TMPDIR", prefix.join("tmp"))
        .env(
            "PATH",
            format!(
                "{}:{}",
                prefix.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("LD_LIBRARY_PATH", prefix.join("lib"))
        .env("OPENSSL_CONF", crate::prefix::ensure_openssl_config(prefix))
        .env("SSL_CERT_FILE", prefix.join("etc/tls/cert.pem"))
        .env("npm_config_prefix", prefix)
        .env("npm_config_cache", prefix.join("home/.npm"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().context("spawn npm install wrangler")?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let mut out_lines = BufReader::new(stdout).lines();
    let mut err_lines = BufReader::new(stderr).lines();
    let mut tail: Vec<String> = Vec::new();
    let status = tokio::time::timeout(std::time::Duration::from_secs(15 * 60), async {
        loop {
            tokio::select! {
                line = out_lines.next_line() => match line {
                    Ok(Some(l)) => { tail.push(l.clone()); on_log(l); }
                    Ok(None) => break,
                    Err(_) => break,
                },
                line = err_lines.next_line() => match line {
                    Ok(Some(l)) => { tail.push(l.clone()); on_log(l); }
                    Ok(None) => {}
                    Err(_) => {}
                },
            }
        }
        child.wait().await
    })
    .await
    .map_err(|_| anyhow!("npm install wrangler timed out after 15 minutes"))?
    .context("wait for npm install wrangler")?;
    if !status.success() {
        let tail = tail
            .iter()
            .rev()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(anyhow!(
            "npm install -g wrangler failed ({status}):\n{tail}"
        ));
    }

    let info = write_wrangler_wrappers(prefix)?;
    on_log(format!(
        "Wrangler {} installed. workerd/esbuild run via the glibc loader wrappers; \
         wrangler dev is best-effort on Android (stock workerd may crash), deploy is the supported path.",
        info.version.as_deref().unwrap_or("(unknown version)")
    ));
    Ok(info)
}

/// Remove wrangler: wrappers plus its npm-global payload dirs.
/// Shared Termux deps (node/npm/glibc) stay.
pub fn uninstall_wrangler(prefix: &Path) -> Result<usize> {
    let mut removed = 0usize;
    for rel in [
        "bin/wrangler",
        "bin/saisoe-workerd",
        "bin/saisoe-esbuild",
    ] {
        let path = prefix.join(rel);
        if path.symlink_metadata().is_ok() && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    for rel in [
        "lib/node_modules/wrangler",
        "lib/node_modules/@cloudflare",
        "lib/node_modules/miniflare",
        "lib/node_modules/esbuild",
        "lib/node_modules/@esbuild",
    ] {
        let path = prefix.join(rel);
        if path.is_dir() && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    if removed == 0 {
        return Err(anyhow!("wrangler is not installed"));
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_prefix() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        for rel in [
            "lib/node_modules/wrangler/bin/wrangler.js",
            "lib/node_modules/@cloudflare/workerd-linux-arm64/bin/workerd",
            "lib/node_modules/@esbuild/linux-arm64/bin/esbuild",
        ] {
            let path = p.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"fake-binary-payload").unwrap();
        }
        std::fs::write(
            p.join("lib/node_modules/wrangler/package.json"),
            r#"{"name":"wrangler","version":"4.177.0"}"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn wrappers_written_with_glibc_loader_and_env() {
        let dir = fake_prefix();
        let info = write_wrangler_wrappers(dir.path()).unwrap();
        assert_eq!(info.version.as_deref(), Some("4.177.0"));
        let wrangler = std::fs::read_to_string(dir.path().join("bin/wrangler")).unwrap();
        assert!(wrangler.contains("MINIFLARE_WORKERD_PATH"));
        assert!(wrangler.contains("OPENSSL_CONF"));
        assert!(wrangler.contains("ESBUILD_BINARY_PATH"));
        assert!(wrangler.contains("bin/saisoe-workerd"));
        assert!(wrangler.contains("lib/node_modules/wrangler/bin/wrangler.js"));
        let workerd = std::fs::read_to_string(dir.path().join("bin/saisoe-workerd")).unwrap();
        assert!(workerd.contains("ld-linux-aarch64.so.1"));
        assert!(workerd.contains("@cloudflare/workerd-linux-arm64/bin/workerd"));
        let esbuild = std::fs::read_to_string(dir.path().join("bin/saisoe-esbuild")).unwrap();
        assert!(esbuild.contains("@esbuild/linux-arm64/bin/esbuild"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("bin/wrangler"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }

    #[test]
    fn zero_byte_workerd_is_a_clear_error() {
        let dir = fake_prefix();
        std::fs::write(
            dir.path()
                .join("lib/node_modules/@cloudflare/workerd-linux-arm64/bin/workerd"),
            b"",
        )
        .unwrap();
        let err = write_wrangler_wrappers(dir.path()).unwrap_err();
        assert!(err.to_string().contains("0 bytes"), "{err}");
    }

    #[test]
    fn uninstall_removes_wrappers_and_payload() {
        let dir = fake_prefix();
        write_wrangler_wrappers(dir.path()).unwrap();
        assert!(installed_wrangler_version(dir.path()).is_some());
        uninstall_wrangler(dir.path()).unwrap();
        assert!(installed_wrangler_version(dir.path()).is_none());
        assert!(!dir.path().join("bin/wrangler").exists());
        assert!(!dir.path().join("bin/saisoe-workerd").exists());
        assert!(uninstall_wrangler(dir.path()).is_err());
    }

    #[test]
    fn missing_payload_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_wrangler_wrappers(dir.path()).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        assert!(installed_wrangler_version(dir.path()).is_none());
    }
}
