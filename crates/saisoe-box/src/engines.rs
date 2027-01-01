use crate::agy_native::{inspect_native_agy_status, install_official_agy_native};
use crate::claude_native::{inspect_native_claude_status, install_official_claude_native};
use crate::codex_native::{inspect_native_codex_status, install_official_codex_native};
use crate::pkg::PkgManager;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeEngineStatus {
    pub id: String,
    pub agent_kind: String,
    pub name: String,
    pub short_name: String,
    pub tagline: String,
    pub protocol: String,
    pub runtime: String,
    pub installed: bool,
    pub prereqs_ready: bool,
    pub prereq_label: String,
    pub version: Option<String>,
    pub sha256: Option<String>,
    pub wrapper_path: String,
    pub default_command: String,
    pub tui_command: String,
    pub auth_hint: String,
    pub upstream_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeEngineInstallResult {
    pub id: String,
    pub version: String,
    pub sha256: Option<String>,
    pub wrapper_path: String,
    pub detail: String,
}

pub fn is_known_engine_id(id: &str) -> bool {
    matches!(id, "claude" | "opencode" | "agy" | "codex")
}

fn which_on_path(bin: &str) -> bool {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            if !dir.is_empty() && PathBuf::from(dir).join(bin).exists() {
                return true;
            }
        }
    }
    false
}

fn has_tool(prefix: &Path, bin: &str) -> bool {
    prefix.join("bin").join(bin).exists()
        || prefix.join("home/.local/bin").join(bin).exists()
        || which_on_path(bin)
}

fn wrapper_is_ours(prefix: &Path, bin_name: &str) -> bool {
    std::fs::read_to_string(prefix.join("bin").join(bin_name))
        .is_ok_and(|script| script.contains("[SaIsoE Code]"))
}

/// Rewrites SaIsoE-written engine wrappers that live in this registry
/// (currently AGY; Claude/Codex wrappers are refreshed by their own
/// modules) so app updates reach existing installs without reinstalling
/// engines. Wrappers not written by SaIsoE Code are left alone. Returns how
/// many wrappers were refreshed.
pub fn refresh_all_engine_wrappers(prefix: &Path, target_pkg: &str) -> usize {
    let mut refreshed = 0;
    if wrapper_is_ours(prefix, "agy")
        && crate::agy_native::write_agy_native_wrapper(prefix, target_pkg).is_ok()
    {
        refreshed += 1;
    }
    refreshed
}

pub fn inspect_all_native_engines(prefix: &Path) -> Vec<NativeEngineStatus> {
    let mut out = Vec::with_capacity(4);

    // 1. Claude Code
    let cn = inspect_native_claude_status(prefix);
    out.push(NativeEngineStatus {
        id: "claude".into(),
        agent_kind: "claude_bridge".into(),
        name: "Claude Code".into(),
        short_name: "Claude".into(),
        tagline: "Official Anthropic Linux ARM64 binary executed via native glibc.".into(),
        protocol: "stream-json".into(),
        runtime: "glibc".into(),
        installed: cn.claude_installed,
        prereqs_ready: cn.glibc_installed && cn.bash_installed && cn.dns_configured,
        prereq_label: if cn.glibc_installed && cn.bash_installed {
            "glibc + bash ready".into()
        } else if cn.glibc_installed {
            "glibc only".into()
        } else {
            "needs glibc + bash".into()
        },
        version: cn.claude_version,
        sha256: cn.claude_sha256,
        wrapper_path: cn.wrapper_path,
        default_command: "native_glibc".into(),
        tui_command: "claude".into(),
        auth_hint: "Open Terminal and run 'claude login', or set ANTHROPIC_API_KEY.".into(),
        upstream_url: "https://docs.anthropic.com/en/docs/claude-code".into(),
    });

    // 2. OpenCode
    let oc_ok = has_tool(prefix, "opencode");
    out.push(NativeEngineStatus {
        id: "opencode".into(),
        agent_kind: "open_code_acp".into(),
        name: "OpenCode".into(),
        short_name: "OpenCode".into(),
        tagline: "Native Bionic ARM64 coding agent with ACP v1 & TUI.".into(),
        protocol: "acp".into(),
        runtime: "bionic".into(),
        installed: oc_ok,
        prereqs_ready: has_tool(prefix, "dash") || has_tool(prefix, "sh"),
        prereq_label: if oc_ok { "bionic ready".into() } else { "bionic pkg".into() },
        version: None,
        sha256: None,
        wrapper_path: prefix.join("bin/opencode").to_string_lossy().to_string(),
        default_command: "opencode acp".into(),
        tui_command: "opencode".into(),
        auth_hint: "Open Terminal and run 'opencode auth login'.".into(),
        upstream_url: "https://github.com/anomalyco/opencode".into(),
    });

    // 3. AGY CLI
    let ag = inspect_native_agy_status(prefix);
    out.push(NativeEngineStatus {
        id: "agy".into(),
        agent_kind: "agy_cli".into(),
        name: "AGY CLI".into(),
        short_name: "AGY".into(),
        tagline: "Official Google Antigravity CLI with ACP v1 & native Bionic execution.".into(),
        protocol: "acp".into(),
        runtime: "bionic".into(),
        installed: ag.installed,
        prereqs_ready: true,
        prereq_label: "standalone".into(),
        version: ag.version,
        sha256: ag.sha512,
        wrapper_path: ag.wrapper_path,
        default_command: "agy acp".into(),
        tui_command: "agy".into(),
        auth_hint: "Open Terminal and run 'agy login', or set GEMINI_API_KEY.".into(),
        upstream_url: "https://antigravity.google".into(),
    });

    // 4. Codex CLI
    let cx = inspect_native_codex_status(prefix);
    out.push(NativeEngineStatus {
        id: "codex".into(),
        agent_kind: "codex_cli".into(),
        name: "Codex CLI".into(),
        short_name: "Codex".into(),
        tagline: "Official OpenAI static ARM64 musl CLI with JSONL exec & TUI resume.".into(),
        protocol: "jsonl".into(),
        runtime: "musl".into(),
        installed: cx.installed,
        prereqs_ready: true,
        prereq_label: "static musl".into(),
        version: cx.version,
        sha256: cx.sha256,
        wrapper_path: cx.wrapper_path,
        default_command: "codex".into(),
        tui_command: "codex".into(),
        auth_hint: "Open Terminal and run 'codex login', or set OPENAI_API_KEY.".into(),
        upstream_url: "https://github.com/openai/codex".into(),
    });


    out
}

async fn ensure_pkg_prereqs<F>(
    prefix: &Path,
    target_pkg: &str,
    pkgs: &[&str],
    log: &Arc<Mutex<F>>,
) -> Result<()>
where
    F: FnMut(String) + Send + 'static,
{
    let mgr = PkgManager::new(prefix.to_path_buf(), target_pkg.to_string(), None);
    {
        if let Ok(mut cb) = log.lock() {
            cb("Updating Bionic package index...".to_string());
        }
    }
    mgr.update().await.context("update package index")?;
    let list: Vec<String> = pkgs.iter().map(|s| (*s).to_string()).collect();
    let log_cb = Arc::clone(log);
    mgr.install(&list, move |l| {
        if let Ok(mut cb) = log_cb.lock() {
            cb(l);
        }
    })
    .await
    .with_context(|| format!("install prerequisite packages: {}", pkgs.join(", ")))?;
    Ok(())
}

pub async fn install_native_engine_by_id<F>(
    id: &str,
    prefix: &Path,
    target_pkg: &str,
    on_log: F,
) -> Result<NativeEngineInstallResult>
where
    F: FnMut(String) + Send + 'static,
{
    let log = Arc::new(Mutex::new(on_log));
    match id {
        "claude" => {
            let l2 = Arc::clone(&log);
            let res = install_official_claude_native(prefix, target_pkg, None, None, move |s| {
                if let Ok(mut cb) = l2.lock() {
                    cb(s);
                }
            })
            .await?;
            Ok(NativeEngineInstallResult {
                id: "claude".into(),
                version: res.version,
                sha256: Some(res.sha256),
                wrapper_path: res.wrapper_path,
                detail: "Installed official Claude Code ARM64 binary.".into(),
            })
        }
        "opencode" => {
            ensure_pkg_prereqs(prefix, target_pkg, &["dash", "ca-certificates", "opencode"], &log)
                .await?;
            Ok(NativeEngineInstallResult {
                id: "opencode".into(),
                version: "latest".into(),
                sha256: None,
                wrapper_path: prefix.join("bin/opencode").to_string_lossy().to_string(),
                detail: "Installed OpenCode native Bionic package.".into(),
            })
        }
        "agy" => {
            let l2 = Arc::clone(&log);
            let res = install_official_agy_native(prefix, target_pkg, None, None, move |s| {
                if let Ok(mut cb) = l2.lock() {
                    cb(s);
                }
            })
            .await?;
            Ok(NativeEngineInstallResult {
                id: "agy".into(),
                version: res.version,
                sha256: Some(res.sha512),
                wrapper_path: res.wrapper_path,
                detail: "Installed official AGY CLI binary.".into(),
            })
        }
        "codex" => {
            let l2 = Arc::clone(&log);
            let res = install_official_codex_native(prefix, target_pkg, None, None, move |s| {
                if let Ok(mut cb) = l2.lock() {
                    cb(s);
                }
            })
            .await?;
            Ok(NativeEngineInstallResult {
                id: "codex".into(),
                version: res.version,
                sha256: Some(res.sha256),
                wrapper_path: res.wrapper_path,
                detail: "Installed official Codex CLI static binary.".into(),
            })
        }
        other => Err(anyhow!("unknown native engine id: `{other}`")),
    }
}

/// Uninstall one engine: remove its binary store
/// (`home/.local/share/<id>`) and wrappers. Config/session data
/// (`~/.claude`, `~/.codex`, ...) and old sessions stay untouched, so
/// nothing crashes; reinstalling brings the engine back as it was.
/// OpenCode is a Termux package: its record + payload go through the
/// package manager. Returns paths removed.
pub fn uninstall_engine_by_id(prefix: &Path, id: &str) -> Result<usize> {
    if !is_known_engine_id(id) {
        return Err(anyhow!("unknown native engine id: `{id}`"));
    }
    let mut removed = 0usize;
    if id == "opencode" {
        let mgr = PkgManager::new(
            prefix.to_path_buf(),
            crate::prefix::DEFAULT_SAISOE_PKG.to_string(),
            None,
        );
        match mgr.uninstall("opencode") {
            Ok(n) => removed += n,
            Err(_) => {
                let bin = prefix.join("bin/opencode");
                if bin.symlink_metadata().is_ok()
                    && crate::prefix::remove_path_any(&bin).is_ok()
                {
                    removed += 1;
                }
            }
        }
    } else {
        let store = prefix.join("home/.local/share").join(id);
        if store.symlink_metadata().is_ok() && crate::prefix::remove_path_any(&store).is_ok() {
            removed += 1;
        }
        let rels = [format!("bin/{id}"), format!("home/.local/bin/{id}")];
        for rel in rels {
            let path = prefix.join(&rel);
            if path.symlink_metadata().is_ok()
                && crate::prefix::remove_path_any(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    if removed == 0 {
        return Err(anyhow!("{id} is not installed"));
    }
    Ok(removed)
}

/// Muse Code was removed in v1.4.21 (static binary killed by Android
/// seccomp). Delete its ~500 MB binary store and SaIsoE wrappers so the
/// space comes back; old sessions parse to the Removed tombstone and
/// stay readable. Returns paths removed.
pub fn cleanup_removed_muse(prefix: &Path) -> usize {
    let mut removed = 0;
    let store = prefix.join("home/.local/share/muse");
    if store.symlink_metadata().is_ok() && crate::prefix::remove_path_any(&store).is_ok() {
        removed += 1;
    }
    for rel in ["bin/muse", "home/.local/bin/muse"] {
        let path = prefix.join(rel);
        if wrapper_is_ours(prefix, "muse") || rel.starts_with("home/") {
            if path.symlink_metadata().is_ok()
                && crate::prefix::remove_path_any(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

/// Hermes Agent was removed (its install kept failing on-device).
/// Delete its prefix venv, SaIsoE wrappers and `~/.hermes` config/skills
/// folder so the space comes back; old sessions parse to the Removed
/// tombstone and stay readable. Foreign `bin/hermes*` wrappers (not
/// written by SaIsoE Code) are left alone. Returns paths removed.
pub fn cleanup_removed_hermes(prefix: &Path) -> usize {
    let mut removed = 0;
    for rel in ["home/.local/share/hermes", "home/.hermes"] {
        let path = prefix.join(rel);
        if path.symlink_metadata().is_ok() && crate::prefix::remove_path_any(&path).is_ok() {
            removed += 1;
        }
    }
    for name in ["hermes", "hermes-acp"] {
        let path = prefix.join("bin").join(name);
        if wrapper_is_ours(prefix, name)
            && path.symlink_metadata().is_ok()
            && crate::prefix::remove_path_any(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefix::DEFAULT_SAISOE_PKG;

    #[test]
    fn inspect_all_native_engines_returns_4_engines() {
        let tmp = tempfile::tempdir().unwrap();
        let list = inspect_all_native_engines(tmp.path());
        assert_eq!(list.len(), 4);
        let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["claude", "opencode", "agy", "codex"]);
        let kinds: Vec<&str> = list.iter().map(|e| e.agent_kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["claude_bridge", "open_code_acp", "agy_cli", "codex_cli"]
        );
        for e in &list {
            assert!(is_known_engine_id(&e.id));
            assert!(!e.default_command.is_empty());
            assert!(!e.tui_command.is_empty());
        }
        // Engines removed in v1.4.12 are no longer known/installable.
        for gone in ["kilo", "qwen", "kimi", "minimax", "deepseek", "openclaw", "muse", "zcode", "hermes"] {
            assert!(!is_known_engine_id(gone), "{gone}");
        }
    }

    #[tokio::test]
    async fn installing_a_removed_engine_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        for gone in ["kilo", "qwen", "kimi", "minimax", "deepseek", "openclaw", "muse", "zcode", "hermes"] {
            let err = install_native_engine_by_id(gone, tmp.path(), DEFAULT_SAISOE_PKG, |_| {})
                .await
                .unwrap_err();
            assert!(err.to_string().contains("unknown native engine id"), "{gone}: {err}");
        }
    }

    #[test]
    fn refresh_all_rewrites_our_wrappers_only() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        // Foreign wrapper: untouched.
        std::fs::write(prefix.join("bin/agy"), "#!/bin/sh\necho foreign\n").unwrap();
        let n = refresh_all_engine_wrappers(prefix, DEFAULT_SAISOE_PKG);
        assert_eq!(n, 0);
        assert!(std::fs::read_to_string(prefix.join("bin/agy")).unwrap().contains("foreign"));
        // Ours but stale: refreshed.
        crate::agy_native::write_agy_native_wrapper(prefix, DEFAULT_SAISOE_PKG).unwrap();
        std::fs::write(prefix.join("bin/agy"), "# [SaIsoE Code] stale\n").unwrap();
        let n = refresh_all_engine_wrappers(prefix, DEFAULT_SAISOE_PKG);
        assert_eq!(n, 1);
        assert!(!std::fs::read_to_string(prefix.join("bin/agy")).unwrap().contains("stale"));
    }

    #[test]
    fn cleanup_removed_hermes_removes_venv_wrappers_and_home() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        std::fs::create_dir_all(prefix.join("home/.local/share/hermes/venv/bin")).unwrap();
        std::fs::write(prefix.join("home/.local/share/hermes/venv/bin/hermes"), "x").unwrap();
        std::fs::create_dir_all(prefix.join("home/.hermes/skills")).unwrap();
        std::fs::write(prefix.join("home/.hermes/config.yaml"), "model: x\n").unwrap();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        for name in ["hermes", "hermes-acp"] {
            std::fs::write(
                prefix.join("bin").join(name),
                "#!/bin/sh\n# [SaIsoE Code] Hermes Agent wrapper\n",
            )
            .unwrap();
        }
        // Unrelated files stay.
        std::fs::write(prefix.join("bin/claude"), "# [SaIsoE Code] Claude\n").unwrap();
        std::fs::create_dir_all(prefix.join("home/.claude")).unwrap();

        assert_eq!(cleanup_removed_hermes(prefix), 4);
        assert!(!prefix.join("home/.local/share/hermes").exists());
        assert!(!prefix.join("home/.hermes").exists());
        assert!(!prefix.join("bin/hermes").exists());
        assert!(!prefix.join("bin/hermes-acp").exists());
        assert!(prefix.join("bin/claude").exists());
        assert!(prefix.join("home/.claude").exists());
        // Idempotent: a second start removes nothing.
        assert_eq!(cleanup_removed_hermes(prefix), 0);

        // A foreign bin/hermes (not written by SaIsoE Code) is left alone.
        std::fs::write(prefix.join("bin/hermes"), "#!/bin/sh\necho foreign\n").unwrap();
        assert_eq!(cleanup_removed_hermes(prefix), 0);
        assert!(prefix.join("bin/hermes").exists());
    }
}
