//! Hermes Agent (Nous Research) installer for the SaIsoE prefix.
//!
//! Upstream's tested Android path is the `termux` extra
//! (`hermes-agent[termux]`: cron + mcp + acp, no uvloop) on Termux
//! Python. SaIsoE Code adapts that to its own prefix instead of running
//! upstream's curl|sh installer: a pinned commit is installed with the
//! prefix `uv` into a dedicated venv under
//! `home/.local/share/hermes/venv`, and thin wrappers expose `hermes`
//! (TUI) and `hermes-acp` (chat sessions). Config lives in
//! `~/.hermes/config.yaml` (HERMES_HOME), written by the daemon's
//! 9router preset and MCP sync; skills spread to `~/.hermes/skills`.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Pinned upstream commit (main, verified 2027-01-01) and the package
/// version it declares. Updates are deliberate pin bumps, never a
/// moving branch on the phone.
pub const HERMES_PINNED_COMMIT: &str = "345d2d4c74ccaf74bd152a17436e6691e323482b";
pub const HERMES_PINNED_VERSION: &str = "1.0.6";
pub const HERMES_REPO: &str = "https://github.com/NousResearch/hermes-agent";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeHermesStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeHermesInstallResult {
    pub version: String,
    pub wrapper_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HermesMeta {
    version: String,
    commit: String,
}

fn hermes_store(prefix: &Path) -> PathBuf {
    prefix.join("home/.local/share/hermes")
}

fn venv_bin(prefix: &Path, name: &str) -> PathBuf {
    hermes_store(prefix).join("venv/bin").join(name)
}

fn read_meta(prefix: &Path) -> Option<HermesMeta> {
    std::fs::read_to_string(hermes_store(prefix).join("saisoe-native.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

pub fn inspect_native_hermes_status(prefix: &Path) -> NativeHermesStatus {
    NativeHermesStatus {
        installed: venv_bin(prefix, "hermes").is_file()
            && venv_bin(prefix, "hermes-acp").is_file()
            && prefix.join("bin/hermes").is_file(),
        version: read_meta(prefix).map(|m| m.version),
        wrapper_path: prefix.join("bin/hermes").to_string_lossy().to_string(),
    }
}

/// A leftover venv from a failed install is reusable only when uv
/// finished creating it (pyvenv.cfg + bin/python). Anything else is
/// half-made and must be replaced, not reused.
pub fn hermes_venv_is_valid(prefix: &Path) -> bool {
    let venv = hermes_store(prefix).join("venv");
    venv.join("pyvenv.cfg").is_file() && venv.join("bin/python").is_file()
}

/// The exact uv commands the installer runs (unit-tested so the pin and
/// the termux extra cannot silently drift). Idempotent over leftovers
/// from a failed install: a valid venv is reused (only pip reruns, so
/// a working Hermes is never wiped before the reinstall succeeds);
/// a half-made venv is replaced with `uv venv --clear` instead of
/// dying with "virtual environment already exists".
pub fn hermes_install_commands(prefix: &Path, reuse_venv: bool) -> Vec<Vec<String>> {
    let venv = hermes_store(prefix).join("venv");
    let python = venv.join("bin/python");
    let mut cmds = Vec::new();
    if !reuse_venv {
        cmds.push(vec![
            "venv".into(),
            "--clear".into(),
            "--python".into(),
            prefix.join("bin/python").to_string_lossy().to_string(),
            venv.to_string_lossy().to_string(),
        ]);
    }
    cmds.push(vec![
        "pip".into(),
        "install".into(),
        "--python".into(),
        python.to_string_lossy().to_string(),
        format!("hermes-agent[termux] @ git+{HERMES_REPO}@{HERMES_PINNED_COMMIT}"),
    ]);
    cmds
}

pub fn write_hermes_wrappers(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
    let shebang = if prefix.to_string_lossy().starts_with("/data/") {
        format!("#!/data/data/{target_pkg}/files/usr/bin/sh")
    } else {
        "#!/bin/sh".to_string()
    };
    let snippet = crate::prefix::prefix_dir_snippet("..");
    for name in ["hermes", "hermes-acp"] {
        let script = format!(
            "{shebang}\n\
             # [SaIsoE Code] Hermes Agent wrapper\n\
             {snippet}\
             HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
             TARGET=\"$PREFIX_DIR/home/.local/share/hermes/venv/bin/{name}\"\n\
             if [ ! -x \"$TARGET\" ]; then\n\
             \x20 echo \"[SaIsoE Code] Hermes Agent is not installed.\" >&2\n\
             \x20 echo \"Open Settings -> Engines -> Hermes Agent to install.\" >&2\n\
             \x20 exit 1\n\
             fi\n\
             export PREFIX=\"$PREFIX_DIR\"\n\
             export HOME=\"$HOME_DIR\"\n\
             export HERMES_HOME=\"${{HERMES_HOME:-$HOME_DIR/.hermes}}\"\n\
             export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
             export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n\
             export PATH=\"$PREFIX_DIR/bin:$PATH\"\n\
export GIT_CONFIG_NOSYSTEM=1\n\
             export GIT_CONFIG_SYSTEM=\"$PREFIX_DIR/etc/gitconfig\"\n\
             export GIT_CONFIG_GLOBAL=\"$HOME_DIR/.gitconfig\"\n\
         export GIT_EXEC_PATH=\"$PREFIX_DIR/libexec/git-core\"
\
         export GIT_TEMPLATE_DIR=\"$PREFIX_DIR/share/git-core/templates\"
\
                          if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
             \x20 export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\" GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\" CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\" REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\" NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"\n\
             fi\n\
             LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" \"$HERMES_HOME\" 2>/dev/null || true\n\
             exec \"$TARGET\" \"$@\"\n"
        );
        write_exec(&prefix.join("bin").join(name), &script)?;
    }
    Ok(prefix.join("bin/hermes"))
}

/// Rewrites SaIsoE-written Hermes wrappers so app updates reach an
/// existing install. Foreign wrappers are left alone.
pub fn refresh_hermes_wrappers(prefix: &Path, target_pkg: &str) -> Result<bool> {
    let is_ours = std::fs::read_to_string(prefix.join("bin/hermes"))
        .is_ok_and(|s| s.contains("[SaIsoE Code]"));
    if !is_ours {
        return Ok(false);
    }
    write_hermes_wrappers(prefix, target_pkg)?;
    Ok(true)
}

fn write_exec(path: &Path, content: &str) -> Result<()> {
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

/// Installs the pinned Hermes into the prefix venv with the prefix uv.
/// Prerequisite packages (python, uv, git, ca-certificates) are ensured
/// by the caller through the package manager.
pub async fn install_hermes_native<F>(
    prefix: &Path,
    target_pkg: &str,
    mut on_log: F,
) -> Result<NativeHermesInstallResult>
where
    F: FnMut(String) + Send,
{
    let uv = prefix.join("bin/uv");
    if !uv.is_file() {
        return Err(anyhow!(
            "uv is not installed in the prefix; install the uv package first"
        ));
    }
    let home = prefix.join("home");
    crate::prefix::ensure_dir(&hermes_store(prefix))
        .context("prepare Hermes store directory")?;
    // A file/symlink squatting on the venv path would make even
    // `uv venv --clear` fail; clear it first.
    let venv = hermes_store(prefix).join("venv");
    if venv.symlink_metadata().is_ok() && !venv.is_dir() {
        crate::prefix::remove_path_any(&venv).context("clear leftover Hermes venv path")?;
    }
    let reuse_venv = hermes_venv_is_valid(prefix);
    if reuse_venv {
        on_log("Reusing existing Hermes venv from previous install attempt".into());
    }
    for args in hermes_install_commands(prefix, reuse_venv) {
        on_log(format!("uv {}", args.join(" ")));
        let mut cmd = tokio::process::Command::new(&uv);
        cmd.args(&args)
            .env("HOME", &home)
            .env("PREFIX", prefix)
            .env("LD_LIBRARY_PATH", prefix.join("lib"))
            .env("UV_CACHE_DIR", home.join(".cache/uv"))
            .env(
                "PATH",
                format!("{}:{}", prefix.join("bin").display(), std::env::var("PATH").unwrap_or_default()),
            )
            .envs(crate::prefix::openssl_env(prefix))
            .envs(crate::prefix::git_env(prefix))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = cmd.output().await.context("run uv for Hermes install")?;
        for line in String::from_utf8_lossy(&out.stdout)
            .lines()
            .chain(String::from_utf8_lossy(&out.stderr).lines())
        {
            if !line.trim().is_empty() {
                on_log(line.to_string());
            }
        }
        if !out.status.success() {
            return Err(anyhow!(
                "Hermes install step failed (uv {}): exit {}",
                args.first().cloned().unwrap_or_default(),
                out.status
            ));
        }
    }
    if !venv_bin(prefix, "hermes").is_file() || !venv_bin(prefix, "hermes-acp").is_file() {
        return Err(anyhow!(
            "Hermes install finished but venv/bin/hermes(-acp) is missing"
        ));
    }
    let meta = HermesMeta {
        version: HERMES_PINNED_VERSION.to_string(),
        commit: HERMES_PINNED_COMMIT.to_string(),
    };
    let meta_path = hermes_store(prefix).join("saisoe-native.json");
    crate::prefix::remove_path_any(&meta_path).context("clear leftover Hermes metadata")?;
    std::fs::write(&meta_path, serde_json::to_string(&meta)?)
        .context("write Hermes metadata")?;
    let wrapper = write_hermes_wrappers(prefix, target_pkg)?;
    on_log(format!(
        "Hermes Agent {HERMES_PINNED_VERSION} installed (pinned commit {})",
        &HERMES_PINNED_COMMIT[..12]
    ));
    Ok(NativeHermesInstallResult {
        version: HERMES_PINNED_VERSION.to_string(),
        wrapper_path: wrapper.to_string_lossy().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_commands_are_pinned_termux_extra() {
        let tmp = tempfile::tempdir().unwrap();
        // Fresh/half-made venv: --clear replaces any leftover instead
        // of dying with "virtual environment already exists".
        let cmds = hermes_install_commands(tmp.path(), false);
        assert_eq!(cmds[0][0], "venv");
        assert!(cmds[0].contains(&"--clear".to_string()), "{:?}", cmds[0]);
        let spec = cmds[1].last().unwrap();
        assert!(spec.contains("hermes-agent[termux]"), "{spec}");
        assert!(spec.contains(HERMES_PINNED_COMMIT), "{spec}");
        assert!(!spec.contains("@main"), "{spec}");
        // Valid leftover venv: reused, only pip reruns.
        let cmds = hermes_install_commands(tmp.path(), true);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0][0], "pip");
    }

    #[test]
    fn venv_validity_needs_pyvenv_cfg_and_python() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!hermes_venv_is_valid(tmp.path()));
        // Half-made leftover (the Poco case: venv dir exists, pip died).
        let venv = hermes_store(tmp.path()).join("venv");
        std::fs::create_dir_all(venv.join("bin")).unwrap();
        assert!(!hermes_venv_is_valid(tmp.path()));
        std::fs::write(venv.join("pyvenv.cfg"), "home = /x\n").unwrap();
        assert!(!hermes_venv_is_valid(tmp.path()));
        std::fs::write(venv.join("bin/python"), "").unwrap();
        assert!(hermes_venv_is_valid(tmp.path()));
    }

    #[test]
    fn wrappers_point_at_venv_and_hermes_home() {
        let tmp = tempfile::tempdir().unwrap();
        write_hermes_wrappers(tmp.path(), "id.volvasight.saisoecode").unwrap();
        for name in ["hermes", "hermes-acp"] {
            let s = std::fs::read_to_string(tmp.path().join("bin").join(name)).unwrap();
            assert!(s.contains(&format!("venv/bin/{name}")), "{s}");
            assert!(s.contains("HERMES_HOME"), "{s}");
        }
        assert!(!inspect_native_hermes_status(tmp.path()).installed);
    }
}
