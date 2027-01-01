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
//! `npm install -g --ignore-scripts wrangler@^4` into the prefix, then the
//! linux-arm64 binary packages explicitly
//! (`@cloudflare/workerd-linux-arm64`, `@esbuild/linux-arm64`, versions
//! matching the installed wrangler tree, `--os=linux --cpu=arm64 --force`).
//! The workerd/esbuild postinstall scripts must never run on-device: Node
//! reports platform `android`, and workerd's install.js rejects it
//! ("Unsupported platform: android arm64 LE", v1.4.15 phone report). The
//! binary packages carry the payload directly, no script needed. Wrappers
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
    /// `None` when workerd is absent/unusable: `wrangler dev` is then
    /// unavailable, but `--version`/`deploy` still work (deploy never
    /// needs a local workerd).
    pub workerd_rel: Option<String>,
    pub workerd_warning: Option<String>,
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

/// Like `find_nonempty`, but the payload must be an aarch64 ELF
/// (e_machine 183): a truncated or wrong-arch download is not installed.
fn find_elf_aarch64(prefix: &Path, candidates: &[&str], what: &str) -> Result<String> {
    let rel = find_nonempty(prefix, candidates, what)?;
    let bytes = std::fs::read(prefix.join(&rel))
        .with_context(|| format!("read {what} binary"))?;
    let is_aarch64_elf = bytes.len() >= 20
        && &bytes[0..4] == b"\x7fELF"
        && u16::from_le_bytes([bytes[18], bytes[19]]) == 183;
    if !is_aarch64_elf {
        return Err(anyhow!(
            "{what} binary at {rel} is not an aarch64 ELF; reinstall wrangler"
        ));
    }
    Ok(rel)
}

/// Catalog truth: wrangler counts as installed only when its wrapper and
/// the esbuild payload deploy needs are really there. A half-failed npm
/// install (package.json present, binaries missing) shows as not
/// installed, so Install/Reinstall is offered again.
pub fn wrangler_ready(prefix: &Path) -> bool {
    installed_wrangler_version(prefix).is_some()
        && find_nonempty(prefix, &["bin/wrangler"], "wrangler").is_ok()
        && find_elf_aarch64(prefix, ESBUILD_CANDIDATES, "esbuild").is_ok()
}

fn package_json(prefix: &Path, rel: &str) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(prefix.join(rel)).ok()?).ok()
}

fn clean_version_spec(spec: &str) -> Option<String> {
    let v = spec.trim().trim_start_matches(['^', '~', '=', 'v', ' ']);
    (!v.is_empty() && v.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .then(|| v.to_string())
}

/// Versions of the native binary packages matching the installed wrangler
/// tree: the nested `workerd`/`esbuild` package.json wins, dependency
/// specs in wrangler/miniflare package.json are the fallback.
pub fn native_binary_versions(prefix: &Path) -> (Option<String>, Option<String>) {
    let version_of = |rels: &[&str]| {
        rels.iter().find_map(|rel| {
            package_json(prefix, rel)?
                .get("version")?
                .as_str()
                .and_then(clean_version_spec)
        })
    };
    let dep_of = |rels: &[&str], name: &str| {
        rels.iter().find_map(|rel| {
            let pkg = package_json(prefix, rel)?;
            ["dependencies", "optionalDependencies"]
                .iter()
                .find_map(|section| {
                    pkg.get(section)?.get(name)?.as_str().and_then(clean_version_spec)
                })
        })
    };
    let workerd = version_of(&[
        "lib/node_modules/wrangler/node_modules/workerd/package.json",
        "lib/node_modules/miniflare/node_modules/workerd/package.json",
        "lib/node_modules/workerd/package.json",
    ])
    .or_else(|| {
        dep_of(
            &[
                "lib/node_modules/miniflare/package.json",
                "lib/node_modules/wrangler/node_modules/miniflare/package.json",
                "lib/node_modules/wrangler/package.json",
            ],
            "workerd",
        )
    });
    let esbuild = version_of(&[
        "lib/node_modules/wrangler/node_modules/esbuild/package.json",
        "lib/node_modules/esbuild/package.json",
    ])
    .or_else(|| {
        dep_of(
            &["lib/node_modules/wrangler/package.json"],
            "esbuild",
        )
    });
    (workerd, esbuild)
}

/// npm commands for the native binary packages. `--ignore-scripts` always:
/// their postinstalls reject the android platform. `--os/--cpu/--force`
/// tell npm the linux-arm64 payload is intended despite Node reporting
/// android. esbuild (deploy) first and required; workerd (dev only) last
/// and optional at the call site.
pub fn native_binary_npm_commands(
    workerd_version: Option<&str>,
    esbuild_version: Option<&str>,
) -> Vec<(String, bool)> {
    let mut cmds = Vec::new();
    if let Some(v) = esbuild_version {
        cmds.push((
            format!(
                "npm install -g --ignore-scripts --no-audit --no-fund --os=linux --cpu=arm64 --force @esbuild/linux-arm64@{v}"
            ),
            true,
        ));
    }
    if let Some(v) = workerd_version {
        cmds.push((
            format!(
                "npm install -g --ignore-scripts --no-audit --no-fund --os=linux --cpu=arm64 --force @cloudflare/workerd-linux-arm64@{v}"
            ),
            false,
        ));
    }
    cmds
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

/// Locate the npm-installed wrangler/esbuild payloads (aarch64 ELF,
/// never a 0-byte stub) and (re)write the bin wrappers. workerd is
/// optional: missing/unusable workerd disables `wrangler dev` only,
/// `--version` and `deploy` keep working.
pub fn write_wrangler_wrappers(prefix: &Path) -> Result<WranglerInfo> {
    let wrangler_js = find_nonempty(prefix, WRANGLER_JS_CANDIDATES, "wrangler")?;
    let esbuild_rel = find_elf_aarch64(prefix, ESBUILD_CANDIDATES, "esbuild")?;
    let (workerd_rel, workerd_warning) =
        match find_elf_aarch64(prefix, WORKERD_CANDIDATES, "workerd") {
            Ok(rel) => (Some(rel), None),
            Err(e) => (None, Some(e.to_string())),
        };

    match &workerd_rel {
        Some(rel) => write_exec(
            &prefix.join("bin/saisoe-workerd"),
            &glibc_wrapper_script(rel),
        )?,
        None => {
            let stale = prefix.join("bin/saisoe-workerd");
            if stale.symlink_metadata().is_ok() {
                let _ = std::fs::remove_file(&stale);
            }
        }
    }
    write_exec(
        &prefix.join("bin/saisoe-esbuild"),
        &glibc_wrapper_script(&esbuild_rel),
    )?;

    let workerd_env = if workerd_rel.is_some() {
        "export MINIFLARE_WORKERD_PATH=\"${MINIFLARE_WORKERD_PATH:-$PREFIX_DIR/bin/saisoe-workerd}\"\n"
    } else {
        "# workerd unavailable: wrangler dev disabled, deploy unaffected\n"
    };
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
         if [ -r \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\"; export CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"; fi\n\
         export GIT_CONFIG_NOSYSTEM=1\n\
         export GIT_CONFIG_SYSTEM=\"$PREFIX_DIR/etc/gitconfig\"\n\
         export GIT_CONFIG_GLOBAL=\"$HOME/.gitconfig\"\n\
         export GIT_EXEC_PATH=\"$PREFIX_DIR/libexec/git-core\"
\
         export GIT_TEMPLATE_DIR=\"$PREFIX_DIR/share/git-core/templates\"
\
         {workerd_env}\
         export ESBUILD_BINARY_PATH=\"${{ESBUILD_BINARY_PATH:-$PREFIX_DIR/bin/saisoe-esbuild}}\"\n\
         exec \"$PREFIX_DIR/bin/node\" \"$PREFIX_DIR/{wrangler_js}\" \"$@\"\n"
    );
    write_exec(&prefix.join("bin/wrangler"), &script)?;

    Ok(WranglerInfo {
        version: installed_wrangler_version(prefix),
        workerd_rel,
        workerd_warning,
        esbuild_rel,
    })
}

/// Run one npm command in the prefix shell, streaming output to the log.
async fn run_npm<F>(prefix: &Path, shell: &Path, command: &str, on_log: &mut F) -> Result<()>
where
    F: FnMut(String) + Send,
{
    let mut cmd = tokio::process::Command::new(shell);
    cmd.arg("-lc")
        .arg(command)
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
        .env("GIT_SSL_CAINFO", prefix.join("etc/tls/cert.pem"))
        .env("CURL_CA_BUNDLE", prefix.join("etc/tls/cert.pem"))
        .envs(crate::prefix::git_env(prefix))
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
    Ok(())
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

    let shell: PathBuf = {
        let bash = prefix.join("bin/bash");
        if bash.exists() {
            bash
        } else {
            PathBuf::from("/system/bin/sh")
        }
    };
    // --ignore-scripts: workerd/esbuild postinstalls reject Node's
    // android platform. Their linux-arm64 binary packages are installed
    // explicitly below, payload included, no script needed.
    on_log(
        "Running npm install -g --ignore-scripts wrangler@^4 (native binaries follow separately)..."
            .to_string(),
    );
    run_npm(
        prefix,
        &shell,
        "npm install -g --ignore-scripts --no-audit --no-fund wrangler@^4",
        &mut on_log,
    )
    .await?;

    let (workerd_version, esbuild_version) = native_binary_versions(prefix);
    if esbuild_version.is_none() {
        return Err(anyhow!(
            "could not determine the esbuild version from the installed wrangler tree; reinstall wrangler"
        ));
    }
    for (command, required) in native_binary_npm_commands(
        workerd_version.as_deref(),
        esbuild_version.as_deref(),
    ) {
        on_log(format!("Running {command} ..."));
        match run_npm(prefix, &shell, &command, &mut on_log).await {
            Ok(()) => {}
            Err(e) if !required => {
                on_log(format!(
                    "Warning: workerd binary package failed ({e}). wrangler deploy still works; wrangler dev is unavailable."
                ));
            }
            Err(e) => return Err(e),
        }
    }
    if workerd_version.is_none() {
        on_log(
            "Warning: could not determine the workerd version; wrangler dev unavailable, deploy unaffected."
                .to_string(),
        );
    }

    let info = write_wrangler_wrappers(prefix)?;
    if let Some(warning) = &info.workerd_warning {
        on_log(format!(
            "Warning: {warning}. wrangler deploy still works; wrangler dev is unavailable."
        ));
    }
    on_log(format!(
        "Wrangler {} installed. esbuild/workerd run via the glibc loader wrappers; \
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
            // Minimal aarch64 ELF header (e_machine 183) + payload.
            let mut elf = vec![0u8; 64];
            elf[0..4].copy_from_slice(b"\x7fELF");
            elf[18..20].copy_from_slice(&183u16.to_le_bytes());
            std::fs::write(&path, &elf).unwrap();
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
    fn zero_byte_workerd_disables_dev_not_deploy() {
        let dir = fake_prefix();
        std::fs::write(
            dir.path()
                .join("lib/node_modules/@cloudflare/workerd-linux-arm64/bin/workerd"),
            b"",
        )
        .unwrap();
        let info = write_wrangler_wrappers(dir.path()).unwrap();
        assert!(info.workerd_rel.is_none());
        assert!(
            info.workerd_warning.as_deref().unwrap().contains("0 bytes"),
            "{:?}",
            info.workerd_warning
        );
        let wrangler = std::fs::read_to_string(dir.path().join("bin/wrangler")).unwrap();
        assert!(!wrangler.contains("MINIFLARE_WORKERD_PATH="));
        assert!(wrangler.contains("ESBUILD_BINARY_PATH"));
        assert!(!dir.path().join("bin/saisoe-workerd").exists());
        assert!(wrangler_ready(dir.path()));
    }

    #[test]
    fn wrong_arch_esbuild_is_a_clear_error() {
        let dir = fake_prefix();
        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86_64
        std::fs::write(
            dir.path()
                .join("lib/node_modules/@esbuild/linux-arm64/bin/esbuild"),
            &elf,
        )
        .unwrap();
        let err = write_wrangler_wrappers(dir.path()).unwrap_err();
        assert!(err.to_string().contains("not an aarch64 ELF"), "{err}");
        assert!(!wrangler_ready(dir.path()));
    }

    #[test]
    fn native_versions_and_commands_match_installed_tree() {
        let dir = fake_prefix();
        let p = dir.path();
        for (rel, body) in [
            (
                "lib/node_modules/wrangler/node_modules/workerd/package.json",
                r#"{"name":"workerd","version":"1.20261217.1"}"#,
            ),
            (
                "lib/node_modules/wrangler/node_modules/esbuild/package.json",
                r#"{"name":"esbuild","version":"0.28.2"}"#,
            ),
        ] {
            let path = p.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let (workerd, esbuild) = native_binary_versions(p);
        assert_eq!(workerd.as_deref(), Some("1.20261217.1"));
        assert_eq!(esbuild.as_deref(), Some("0.28.2"));
        let cmds = native_binary_npm_commands(workerd.as_deref(), esbuild.as_deref());
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].1, "esbuild required");
        assert!(!cmds[1].1, "workerd optional");
        for (cmd, _) in &cmds {
            assert!(cmd.contains("--ignore-scripts"), "{cmd}");
            assert!(cmd.contains("--os=linux --cpu=arm64 --force"), "{cmd}");
            assert!(!cmd.contains("allow-scripts"), "{cmd}");
        }
        assert!(cmds[0].0.contains("@esbuild/linux-arm64@0.28.2"));
        assert!(cmds[1]
            .0
            .contains("@cloudflare/workerd-linux-arm64@1.20261217.1"));
    }

    #[test]
    fn half_failed_install_is_not_ready() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("lib/node_modules/wrangler")).unwrap();
        std::fs::write(
            p.join("lib/node_modules/wrangler/package.json"),
            r#"{"name":"wrangler","version":"4.177.0"}"#,
        )
        .unwrap();
        assert!(installed_wrangler_version(p).is_some());
        assert!(!wrangler_ready(p));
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
