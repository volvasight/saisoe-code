use crate::agy_native::{inspect_native_agy_status, install_official_agy_native};
use crate::claude_native::{inspect_native_claude_status, install_official_claude_native};
use crate::codex_native::{inspect_native_codex_status, install_official_codex_native};
use crate::pkg::{bootstrap_prefix, ensure_dns_files, PkgManager};
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tar::Archive;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::process::Command;

pub const KILO_RELEASES_BASE: &str = "https://github.com/Kilo-Org/kilocode/releases";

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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NativeEngineMeta {
    version: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    entry: Option<String>,
}

struct NpmEngineSpec {
    id: &'static str,
    agent_kind: &'static str,
    name: &'static str,
    short_name: &'static str,
    tagline: &'static str,
    npm_pkg: &'static str,
    bin_name: &'static str,
    default_command: &'static str,
    tui_command: &'static str,
    auth_hint: &'static str,
    upstream_url: &'static str,
}

const NPM_ENGINES: &[NpmEngineSpec] = &[
    NpmEngineSpec {
        id: "qwen",
        agent_kind: "qwen_cli",
        name: "Qwen Code",
        short_name: "Qwen",
        tagline: "Alibaba QwenLM coding agent with ACP, MCP, skills & multi-model support.",
        npm_pkg: "@qwen-code/qwen-code",
        bin_name: "qwen",
        default_command: "qwen --acp",
        tui_command: "qwen",
        auth_hint: "Open Terminal and run 'qwen' -> /auth, or set DASHSCOPE_API_KEY.",
        upstream_url: "https://github.com/QwenLM/qwen-code",
    },
    NpmEngineSpec {
        id: "kimi",
        agent_kind: "kimi_cli",
        name: "Kimi Code",
        short_name: "Kimi",
        tagline: "Moonshot AI Kimi Code CLI with ACP, subagents & MCP tooling.",
        npm_pkg: "@moonshot-ai/kimi-code",
        bin_name: "kimi",
        default_command: "kimi acp",
        tui_command: "kimi",
        auth_hint: "Open Terminal and run 'kimi' -> /login, or set MOONSHOT_API_KEY.",
        upstream_url: "https://github.com/MoonshotAI/kimi-code",
    },
    NpmEngineSpec {
        id: "minimax",
        agent_kind: "minimax_cli",
        name: "MiniMax Code",
        short_name: "MiniMax",
        tagline: "MiniMax terminal coding agent (mcode) with resumable sessions & ACP.",
        npm_pkg: "@minimax-ai/code",
        bin_name: "mcode",
        default_command: "mcode acp",
        tui_command: "mcode",
        auth_hint: "Open Terminal and run 'mcode' to sign in, or set MINIMAX_API_KEY.",
        upstream_url: "https://agent.minimax.io",
    },
    NpmEngineSpec {
        id: "deepseek",
        agent_kind: "deepseek_cli",
        name: "DeepSeek Harness",
        short_name: "DeepSeek",
        tagline: "Official @deepseek-ai/dsh profile-based agent harness with ACP & Cordis plugins.",
        npm_pkg: "@deepseek-ai/dsh",
        bin_name: "dsh",
        default_command: "dsh --profile acp",
        tui_command: "dsh --profile tui",
        auth_hint: "Open Terminal and configure dsh auth, or set DEEPSEEK_API_KEY.",
        upstream_url: "https://www.npmjs.com/package/@deepseek-ai/dsh",
    },
    NpmEngineSpec {
        id: "openclaw",
        agent_kind: "openclaw_cli",
        name: "OpenClaw",
        short_name: "OpenClaw",
        tagline: "Multi-channel AI gateway, Control UI & ACP bridge over local Node 24.",
        npm_pkg: "openclaw",
        bin_name: "openclaw",
        default_command: "openclaw acp",
        tui_command: "openclaw tui",
        auth_hint: "Run 'openclaw gateway' or configure provider keys before launching ACP.",
        upstream_url: "https://github.com/openclaw/openclaw",
    },
];

pub fn detect_kilo_asset() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        return "kilo-linux-x64-musl.tar.gz";
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        return "kilo-linux-arm64-musl.tar.gz";
    }
}

pub fn is_known_engine_id(id: &str) -> bool {
    matches!(
        id,
        "claude"
            | "opencode"
            | "agy"
            | "codex"
            | "kilo"
            | "qwen"
            | "kimi"
            | "minimax"
            | "deepseek"
            | "openclaw"
            | "hermes"
            | "zcode"
            | "muse"
    )
}

fn engine_home_root(prefix: &Path, id: &str) -> PathBuf {
    prefix.join("home/.local/share").join(id)
}

fn engine_meta_path(prefix: &Path, id: &str) -> PathBuf {
    engine_home_root(prefix, id).join("saisoe-native.json")
}

fn read_meta(prefix: &Path, id: &str) -> Option<NativeEngineMeta> {
    std::fs::read_to_string(engine_meta_path(prefix, id))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

fn write_meta(prefix: &Path, id: &str, meta: &NativeEngineMeta) -> Result<()> {
    let p = engine_meta_path(prefix, id);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&p, serde_json::to_string_pretty(meta)?)?;
    Ok(())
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

fn find_tool(prefix: &Path, bin: &str) -> Option<PathBuf> {
    let p1 = prefix.join("bin").join(bin);
    if p1.exists() {
        return Some(p1);
    }
    let p2 = prefix.join("home/.local/bin").join(bin);
    if p2.exists() {
        return Some(p2);
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let cand = PathBuf::from(dir).join(bin);
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

fn write_exec_file(path: &Path, content: &str) -> Result<()> {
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

fn shell_shebang(prefix: &Path, target_pkg: &str) -> String {
    let pkg_str = target_pkg;
    if prefix.to_string_lossy().starts_with("/data/") {
        format!("#!/data/data/{pkg_str}/files/usr/bin/sh")
    } else {
        "#!/bin/sh".to_string()
    }
}


/// Rewrites the Kilo launcher of an existing installation so app updates
/// reach it without reinstalling. Launchers not written by SaIsoE Code are
/// left alone.
pub fn refresh_kilo_wrapper(prefix: &Path, target_pkg: &str) -> Result<bool> {
    let is_ours = std::fs::read_to_string(prefix.join("bin/kilo"))
        .is_ok_and(|script| script.contains("[SaIsoE Code]"));
    if !is_ours {
        return Ok(false);
    }
    write_kilo_wrapper(prefix, target_pkg)?;
    Ok(true)
}

pub fn write_kilo_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
    let shebang = shell_shebang(prefix, target_pkg);
    let make_script = |rel: &str| {
        let prefix_snippet = crate::prefix::prefix_dir_snippet(rel);
        format!(
            "{shebang}\n\
             {prefix_snippet}\
             HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
             KILO_ELF=\"$HOME_DIR/.local/share/kilo/current\"\n\
             if [ ! -x \"$KILO_ELF\" ]; then\n\
               echo \"[SaIsoE Code] Kilo CLI binary not found at $KILO_ELF\"\n\
               echo \"Open Settings -> Engines -> Kilo Code to install.\"\n\
               exit 1\n\
             fi\n\
             unset LD_PRELOAD\n\
             unset LD_LIBRARY_PATH\n\
             export PREFIX=\"$PREFIX_DIR\"\n\
             export HOME=\"$HOME_DIR\"\n\
             export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
             if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
               export SSL_CERT_FILE=\"${{SSL_CERT_FILE:-$PREFIX_DIR/etc/tls/cert.pem}}\"\n\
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
             LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" 2>/dev/null || true\n\
             exec \"$KILO_ELF\" \"$@\"\n"
        )
    };
    crate::prefix::write_shell_env_script(prefix)?;
    let bin_wrapper = prefix.join("bin/kilo");
    write_exec_file(&bin_wrapper, &make_script(".."))?;
    let local_wrapper = prefix.join("home/.local/bin/kilo");
    write_exec_file(&local_wrapper, &make_script("../../.."))?;
    Ok(bin_wrapper)
}

pub fn write_npm_engine_wrapper(
    prefix: &Path,
    target_pkg: &str,
    id: &str,
    bin_name: &str,
    entry_rel_from_root: &str,
) -> Result<PathBuf> {
    let shebang = shell_shebang(prefix, target_pkg);
    let make_script = |rel: &str| {
        let prefix_snippet = crate::prefix::prefix_dir_snippet(rel);
        format!(
            "{shebang}\n\
             {prefix_snippet}\
             HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
             ENTRY_JS=\"$HOME_DIR/.local/share/{id}/{entry_rel_from_root}\"\n\
             if [ ! -f \"$ENTRY_JS\" ]; then\n\
               echo \"[SaIsoE Code] {bin_name} entrypoint not found at $ENTRY_JS\"\n\
               echo \"Open Settings -> Engines to install.\"\n\
               exit 1\n\
             fi\n\
             if [ -x \"$PREFIX_DIR/bin/node\" ]; then\n\
               NODE_BIN=\"$PREFIX_DIR/bin/node\"\n\
             elif command -v node >/dev/null 2>&1; then\n\
               NODE_BIN=\"$(command -v node)\"\n\
             else\n\
               echo \"[SaIsoE Code] Node.js runtime not found. Install nodejs-lts in Settings -> Packages.\"\n\
               exit 1\n\
             fi\n\
             export PREFIX=\"$PREFIX_DIR\"\n\
             export HOME=\"$HOME_DIR\"\n\
             export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
             if [ -d \"$PREFIX_DIR/lib\" ]; then\n\
               export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n\
             fi\n\
             if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
               export SSL_CERT_FILE=\"${{SSL_CERT_FILE:-$PREFIX_DIR/etc/tls/cert.pem}}\"\n\
               export NODE_EXTRA_CA_CERTS=\"${{NODE_EXTRA_CA_CERTS:-$PREFIX_DIR/etc/tls/cert.pem}}\"\n\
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
             LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" 2>/dev/null || true\n\
             exec \"$NODE_BIN\" \"$ENTRY_JS\" \"$@\"\n"
        )
    };
    crate::prefix::write_shell_env_script(prefix)?;
    let bin_wrapper = prefix.join("bin").join(bin_name);
    write_exec_file(&bin_wrapper, &make_script(".."))?;
    let local_wrapper = prefix.join("home/.local/bin").join(bin_name);
    write_exec_file(&local_wrapper, &make_script("../../.."))?;
    Ok(bin_wrapper)
}

pub fn write_hermes_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
    let shebang = shell_shebang(prefix, target_pkg);
    let make_script = |rel: &str| {
        let prefix_snippet = crate::prefix::prefix_dir_snippet(rel);
        format!(
            "{shebang}\n\
             {prefix_snippet}\
             HOME_DIR=\"${{HOME:-$PREFIX_DIR/home}}\"\n\
             HERMES_BIN=\"$HOME_DIR/.local/share/hermes/venv/bin/hermes\"\n\
             if [ ! -x \"$HERMES_BIN\" ]; then\n\
               echo \"[SaIsoE Code] Hermes Agent binary not found at $HERMES_BIN\"\n\
               echo \"Open Settings -> Engines -> Hermes Agent to install.\"\n\
               exit 1\n\
             fi\n\
             export PREFIX=\"$PREFIX_DIR\"\n\
             export HOME=\"$HOME_DIR\"\n\
             export HERMES_HOME=\"${{HERMES_HOME:-$HOME_DIR/.hermes}}\"\n\
             export TMPDIR=\"${{TMPDIR:-$PREFIX_DIR/tmp}}\"\n\
             if [ -d \"$PREFIX_DIR/lib\" ]; then\n\
               export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n\
             fi\n\
             if [ -f \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then\n\
               export SSL_CERT_FILE=\"${{SSL_CERT_FILE:-$PREFIX_DIR/etc/tls/cert.pem}}\"\n\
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
             LD_LIBRARY_PATH=\"$PREFIX_DIR/lib\" mkdir -p \"$TMPDIR\" \"$HERMES_HOME\" 2>/dev/null || true\n\
             exec \"$HERMES_BIN\" \"$@\"\n"
        )
    };
    crate::prefix::write_shell_env_script(prefix)?;
    let bin_wrapper = prefix.join("bin/hermes");
    write_exec_file(&bin_wrapper, &make_script(".."))?;
    let local_wrapper = prefix.join("home/.local/bin/hermes");
    write_exec_file(&local_wrapper, &make_script("../../.."))?;
    Ok(bin_wrapper)
}

pub fn write_zcode_wrapper(prefix: &Path, target_pkg: &str) -> Result<PathBuf> {
    write_npm_engine_wrapper(
        prefix,
        target_pkg,
        "zcode",
        "zcode",
        "src/apps/zcode-cli/packages/cli/dist/zcode.cjs",
    )
}

fn wrapper_is_ours(prefix: &Path, bin_name: &str) -> bool {
    std::fs::read_to_string(prefix.join("bin").join(bin_name))
        .is_ok_and(|script| script.contains("[SaIsoE Code]"))
}

/// Rewrites every SaIsoE-written engine wrapper (Kilo, npm engines, Hermes,
/// ZCode, AGY) so app updates reach existing installs without reinstalling
/// engines. Wrappers not written by SaIsoE Code are left alone. Returns how
/// many wrappers were refreshed.
pub fn refresh_all_engine_wrappers(prefix: &Path, target_pkg: &str) -> usize {
    let mut refreshed = 0;
    if refresh_kilo_wrapper(prefix, target_pkg).unwrap_or(false) {
        refreshed += 1;
    }
    for spec in NPM_ENGINES {
        if !wrapper_is_ours(prefix, spec.bin_name) {
            continue;
        }
        if let Some(entry) = read_meta(prefix, spec.id).and_then(|m| m.entry) {
            if write_npm_engine_wrapper(prefix, target_pkg, spec.id, spec.bin_name, &entry).is_ok() {
                refreshed += 1;
            }
        }
    }
    if wrapper_is_ours(prefix, "hermes") && write_hermes_wrapper(prefix, target_pkg).is_ok() {
        refreshed += 1;
    }
    if wrapper_is_ours(prefix, "zcode") && write_zcode_wrapper(prefix, target_pkg).is_ok() {
        refreshed += 1;
    }
    if wrapper_is_ours(prefix, "agy")
        && crate::agy_native::write_agy_native_wrapper(prefix, target_pkg).is_ok()
    {
        refreshed += 1;
    }
    refreshed
}

pub fn inspect_all_native_engines(prefix: &Path) -> Vec<NativeEngineStatus> {
    let mut out = Vec::with_capacity(13);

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

    // 5. Kilo Code (static ARM64 musl)
    let kilo_cur = engine_home_root(prefix, "kilo").join("current");
    let kilo_cur_ok = std::fs::canonicalize(&kilo_cur)
        .map(|p| p.is_file())
        .unwrap_or(false)
        || kilo_cur.is_file();
    let kilo_installed = kilo_cur_ok && (prefix.join("bin/kilo").exists() || prefix.join("home/.local/bin/kilo").exists());
    let kilo_meta = read_meta(prefix, "kilo");
    out.push(NativeEngineStatus {
        id: "kilo".into(),
        agent_kind: "kilo_cli".into(),
        name: "Kilo Code".into(),
        short_name: "Kilo".into(),
        tagline: "Official static ARM64 Kilo CLI with 500+ models, ACP v1 & TUI.".into(),
        protocol: "acp".into(),
        runtime: "musl".into(),
        installed: kilo_installed,
        prereqs_ready: true,
        prereq_label: "static musl".into(),
        version: kilo_meta.as_ref().map(|m| m.version.clone()),
        sha256: kilo_meta.and_then(|m| m.sha256),
        wrapper_path: prefix.join("bin/kilo").to_string_lossy().to_string(),
        default_command: "kilo acp".into(),
        tui_command: "kilo".into(),
        auth_hint: "Open Terminal and run 'kilo' to sign in, or set KILOCODE_API_KEY.".into(),
        upstream_url: "https://github.com/Kilo-Org/kilocode".into(),
    });

    // 6-10. Node.js 24 LTS native Bionic engines
    let node_ready = has_tool(prefix, "node") && has_tool(prefix, "npm");
    for spec in NPM_ENGINES {
        let meta = read_meta(prefix, spec.id);
        let wrapper = prefix.join("bin").join(spec.bin_name);
        let installed = has_tool(prefix, spec.bin_name)
            && (meta.is_some()
                || engine_home_root(prefix, spec.id).join("node_modules").exists()
                || which_on_path(spec.bin_name));
        out.push(NativeEngineStatus {
            id: spec.id.into(),
            agent_kind: spec.agent_kind.into(),
            name: spec.name.into(),
            short_name: spec.short_name.into(),
            tagline: spec.tagline.into(),
            protocol: "acp".into(),
            runtime: "node-bionic".into(),
            installed,
            prereqs_ready: node_ready,
            prereq_label: if node_ready {
                "Node 24 ready".into()
            } else {
                "needs nodejs-lts".into()
            },
            version: meta.as_ref().map(|m| m.version.clone()),
            sha256: meta.and_then(|m| m.sha256),
            wrapper_path: wrapper.to_string_lossy().to_string(),
            default_command: spec.default_command.into(),
            tui_command: spec.tui_command.into(),
            auth_hint: spec.auth_hint.into(),
            upstream_url: spec.upstream_url.into(),
        });
    }

    // 11. Hermes Agent (Python + uv isolated venv)
    let py_ready = has_tool(prefix, "python3") && has_tool(prefix, "uv");
    let hermes_venv_bin = engine_home_root(prefix, "hermes").join("venv/bin/hermes");
    let hermes_installed = (hermes_venv_bin.exists() && prefix.join("bin/hermes").exists())
        || which_on_path("hermes");
    let hermes_meta = read_meta(prefix, "hermes");
    out.push(NativeEngineStatus {
        id: "hermes".into(),
        agent_kind: "hermes_cli".into(),
        name: "Hermes Agent".into(),
        short_name: "Hermes".into(),
        tagline: "Nous Research self-improving agent with skills, Cron & ACP adapter.".into(),
        protocol: "acp".into(),
        runtime: "python-uv".into(),
        installed: hermes_installed,
        prereqs_ready: py_ready,
        prereq_label: if py_ready {
            "python + uv ready".into()
        } else {
            "needs python + uv".into()
        },
        version: hermes_meta.as_ref().map(|m| m.version.clone()),
        sha256: hermes_meta.and_then(|m| m.sha256),
        wrapper_path: prefix.join("bin/hermes").to_string_lossy().to_string(),
        default_command: "hermes acp".into(),
        tui_command: "hermes".into(),
        auth_hint: "Open Terminal and run 'hermes' to configure providers or login.".into(),
        upstream_url: "https://github.com/NousResearch/hermes-agent".into(),
    });

    // 12. ZCode (source-built @zcode/cli over Node 24)
    let zcode_entry =
        engine_home_root(prefix, "zcode").join("src/apps/zcode-cli/packages/cli/dist/zcode.cjs");
    let zcode_ready = node_ready && has_tool(prefix, "git");
    let zcode_installed = (zcode_entry.exists() && prefix.join("bin/zcode").exists())
        || which_on_path("zcode");
    let zcode_meta = read_meta(prefix, "zcode");
    out.push(NativeEngineStatus {
        id: "zcode".into(),
        agent_kind: "zcode_cli".into(),
        name: "ZCode".into(),
        short_name: "ZCode".into(),
        tagline: "Zhipu AI / zai-org agentic CLI built natively with Node 24 & pnpm.".into(),
        protocol: "stream-json".into(),
        runtime: "node-bionic".into(),
        installed: zcode_installed,
        prereqs_ready: zcode_ready,
        prereq_label: if zcode_ready {
            "Node 24 + git ready".into()
        } else {
            "needs nodejs-lts + git".into()
        },
        version: zcode_meta.as_ref().map(|m| m.version.clone()),
        sha256: zcode_meta.and_then(|m| m.sha256),
        wrapper_path: prefix.join("bin/zcode").to_string_lossy().to_string(),
        default_command: "zcode".into(),
        tui_command: "zcode".into(),
        auth_hint: "Open Terminal and run 'zcode login', or set ZHIPU_API_KEY.".into(),
        upstream_url: "https://github.com/zai-org/ZCode".into(),
    });

    // 13. Muse Code (Meta static binary, large download)
    let muse = crate::muse_native::inspect_native_muse_status(prefix);
    out.push(NativeEngineStatus {
        id: "muse".into(),
        agent_kind: "muse_code_cli".into(),
        name: "Muse Code".into(),
        short_name: "Muse".into(),
        tagline: "Meta's Muse Code CLI. Large download (hundreds of MB); routed via 9router/NVIDIA backup when the preset is on.".into(),
        protocol: "stream-json".into(),
        runtime: "static".into(),
        installed: muse.installed,
        prereqs_ready: true,
        prereq_label: "static binary, no prereqs".into(),
        version: muse.version,
        sha256: muse.sha256,
        wrapper_path: muse.wrapper_path,
        default_command: "muse".into(),
        tui_command: "muse".into(),
        auth_hint: "With the 9router preset on, no Meta login is needed. Otherwise run 'muse login' in Terminal.".into(),
        upstream_url: "https://dev.meta.ai/docs/muse-code".into(),
    });

    out
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sanitize_tag(tag: &str) -> Result<(String, String)> {
    let clean = tag.trim().trim_end_matches('/');
    if clean.is_empty()
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(anyhow!("invalid release tag: `{clean}`"));
    }
    let display = clean.strip_prefix('v').unwrap_or(clean).to_string();
    Ok((clean.to_string(), display))
}

fn extract_kilo_tar_gz(archive_path: &Path, dest_bin: &Path) -> Result<u64> {
    let file = std::fs::File::open(archive_path)
        .with_context(|| format!("open {}", archive_path.display()))?;
    let gz = GzDecoder::new(BufReader::with_capacity(64 * 1024, file));
    let mut archive = Archive::new(gz);
    for entry in archive.entries().context("read Kilo tar.gz entries")? {
        let mut entry = entry.context("read tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("tar entry path")?.to_path_buf();
        if path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return Err(anyhow!("unsafe path in Kilo archive: {}", path.display()));
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if file_name == "kilo" || file_name == "kilocode" {
            entry.unpack(dest_bin).context("unpack Kilo binary")?;
            return Ok(std::fs::metadata(dest_bin)?.len());
        }
    }
    Err(anyhow!("Kilo archive contained no `kilo` executable"))
}

pub async fn install_kilo_native<F>(
    prefix: &Path,
    target_pkg: &str,
    asset_override: Option<&str>,
    releases_base_override: Option<&str>,
    version_override: Option<&str>,
    mut on_log: F,
) -> Result<NativeEngineInstallResult>
where
    F: FnMut(String) + Send,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;

    let asset = asset_override.unwrap_or(detect_kilo_asset());
    let base = releases_base_override
        .unwrap_or(KILO_RELEASES_BASE)
        .trim_end_matches('/');

    let no_redirect = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("saisoe-box/", env!("CARGO_PKG_VERSION"), " (Android ARM64)"))
        .build()
        .unwrap_or_default();
    let http = reqwest::Client::builder()
        .user_agent(concat!("saisoe-box/", env!("CARGO_PKG_VERSION"), " (Android ARM64)"))
        .build()
        .unwrap_or_default();

    let (tag, version) = if let Some(v) = version_override {
        sanitize_tag(v)?
    } else {
        on_log(format!("Checking Kilo Code releases ({asset})..."));
        let latest_url = format!("{base}/latest");
        let resp = no_redirect
            .get(&latest_url)
            .send()
            .await
            .with_context(|| format!("GET {latest_url}"))?;
        let raw_tag = if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("missing Location header from {latest_url}"))?;
            loc.rsplit('/').next().unwrap_or("").trim().to_string()
        } else if resp.status().is_success() {
            resp.text().await?.trim().to_string()
        } else {
            return Err(anyhow!(
                "HTTP {} checking latest Kilo Code release at {latest_url}",
                resp.status()
            ));
        };
        sanitize_tag(&raw_tag)?
    };
    on_log(format!("Installing Kilo Code {version} (tag {tag})..."));

    let sums_url = format!("{base}/download/{tag}/kilo-cli-SHA256SUMS");
    let expected_sha = match http.get(&sums_url).send().await {
        Ok(r) if r.status().is_success() => r.text().await.ok().and_then(|txt| {
            for line in txt.lines() {
                let mut parts = line.split_whitespace();
                let hash = parts.next()?.trim().to_ascii_lowercase();
                let name = parts.next()?.trim().trim_start_matches('*');
                if (name == asset || name.ends_with(&format!("/{asset}"))) && is_hex_sha256(&hash) {
                    return Some(hash);
                }
            }
            None
        }),
        _ => None,
    };

    let root = engine_home_root(prefix, "kilo");
    let versions_dir = root.join("versions").join(&version);
    std::fs::create_dir_all(&versions_dir)?;
    let tmp_archive = root.join(format!("{version}.tar.gz.tmp"));
    let tmp_bin = versions_dir.join("kilo.tmp");
    let final_bin = versions_dir.join("kilo");

    let dl_url = format!("{base}/download/{tag}/{asset}");
    on_log(format!("Downloading {asset}..."));
    let mut resp = http
        .get(&dl_url)
        .send()
        .await
        .with_context(|| format!("GET {dl_url}"))?
        .error_for_status()
        .context("Kilo CLI download HTTP error")?;

    let mut file = tokio::fs::File::create(&tmp_archive).await?;
    let mut hasher = Sha256::new();
    let total = resp.content_length().unwrap_or(0);
    let mut downloaded = 0u64;
    let mut next_log = 5 * 1024 * 1024u64;
    while let Some(chunk) = resp.chunk().await.context("read Kilo download stream")? {
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if downloaded >= next_log {
            if total > 0 {
                on_log(format!(
                    "Downloading Kilo Code: {} MB / {} MB ({}%)",
                    downloaded / (1024 * 1024),
                    total / (1024 * 1024),
                    (downloaded * 100) / total
                ));
            }
            next_log = downloaded + 5 * 1024 * 1024;
        }
    }
    file.flush().await?;
    drop(file);

    let got_sha = hex::encode(hasher.finalize());
    if let Some(expected) = expected_sha {
        if got_sha != expected {
            let _ = std::fs::remove_file(&tmp_archive);
            return Err(anyhow!(
                "Kilo Code archive SHA-256 mismatch: expected {expected}, got {got_sha}"
            ));
        }
        on_log("Verified Kilo Code archive SHA-256.".to_string());
    }

    on_log("Extracting Kilo Code binary...".to_string());
    let a_clone = tmp_archive.clone();
    let b_clone = tmp_bin.clone();
    let extract_res = tokio::task::spawn_blocking(move || extract_kilo_tar_gz(&a_clone, &b_clone))
        .await
        .context("join Kilo extract task")?;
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
    if final_bin.exists() {
        let _ = std::fs::remove_file(&final_bin);
    }
    std::fs::rename(&tmp_bin, &final_bin)?;

    let current_link = root.join("current");
    let _ = std::fs::remove_file(&current_link);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&final_bin, &current_link)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(&final_bin, &current_link)?;
    }

    let wrapper = write_kilo_wrapper(prefix, target_pkg)?;
    write_meta(
        prefix,
        "kilo",
        &NativeEngineMeta {
            version: version.clone(),
            sha256: Some(got_sha.clone()),
            entry: None,
        },
    )?;
    on_log(format!("Kilo Code {version} ready ({} MB).", size / (1024 * 1024)));
    Ok(NativeEngineInstallResult {
        id: "kilo".into(),
        version,
        sha256: Some(got_sha),
        wrapper_path: wrapper.to_string_lossy().to_string(),
        detail: "Static ARM64 musl binary verified and installed.".into(),
    })
}

fn build_child_env(prefix: &Path) -> Vec<(String, String)> {
    let home = prefix.join("home");
    let bin = prefix.join("bin");
    let local_bin = home.join(".local/bin");
    let cur_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let mut env = vec![
        (
            "PATH".into(),
            format!("{}:{}:{cur_path}", bin.display(), local_bin.display()),
        ),
        ("PREFIX".into(), prefix.to_string_lossy().to_string()),
        ("HOME".into(), home.to_string_lossy().to_string()),
        ("TMPDIR".into(), prefix.join("tmp").to_string_lossy().to_string()),
        ("NPM_CONFIG_UPDATE_NOTIFIER".into(), "false".into()),
    ];
    let lib = prefix.join("lib");
    if lib.exists() {
        env.push(("LD_LIBRARY_PATH".into(), lib.to_string_lossy().to_string()));
    }
    let cert = prefix.join("etc/tls/cert.pem");
    if cert.exists() {
        let cs = cert.to_string_lossy().to_string();
        env.push(("SSL_CERT_FILE".into(), cs.clone()));
        env.push(("NODE_EXTRA_CA_CERTS".into(), cs));
    }
    env
}

async fn run_cmd_streamed<F>(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    env: &[(String, String)],
    log: &Arc<Mutex<F>>,
) -> Result<()>
where
    F: FnMut(String) + Send + 'static,
{
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn {} {}", program.display(), args.join(" ")))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let log1 = Arc::clone(log);
    let t1 = tokio::spawn(async move {
        if let Some(out) = stdout {
            let mut lines = TokioBufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    if let Ok(mut cb) = log1.lock() {
                        cb(line);
                    }
                }
            }
        }
    });
    let log2 = Arc::clone(log);
    let t2 = tokio::spawn(async move {
        if let Some(err) = stderr {
            let mut lines = TokioBufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    if let Ok(mut cb) = log2.lock() {
                        cb(line);
                    }
                }
            }
        }
    });
    let status = child.wait().await?;
    let _ = t1.await;
    let _ = t2.await;
    if !status.success() {
        return Err(anyhow!(
            "`{} {}` exited with {status}",
            program.display(),
            args.join(" ")
        ));
    }
    Ok(())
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

fn find_npm_bin_entry(root: &Path, npm_pkg: &str, bin_name: &str) -> Result<(String, String)> {
    let pkg_json = root.join("node_modules").join(npm_pkg).join("package.json");
    let raw = std::fs::read_to_string(&pkg_json)
        .with_context(|| format!("read {}", pkg_json.display()))?;
    let parsed: serde_json::Value = serde_json::from_str(&raw)?;
    let version = parsed
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("installed")
        .to_string();
    let rel_bin = match parsed.get("bin") {
        Some(serde_json::Value::String(s)) => s.trim_start_matches("./").to_string(),
        Some(serde_json::Value::Object(map)) => map
            .get(bin_name)
            .or_else(|| map.values().next())
            .and_then(|v| v.as_str())
            .map(|s| s.trim_start_matches("./").to_string())
            .ok_or_else(|| anyhow!("{npm_pkg} package.json has no usable bin entry"))?,
        _ => return Err(anyhow!("{npm_pkg} package.json missing bin field")),
    };
    let entry_rel = format!("node_modules/{npm_pkg}/{rel_bin}");
    Ok((version, entry_rel))
}

async fn install_npm_engine_native<F>(
    spec: &NpmEngineSpec,
    prefix: &Path,
    target_pkg: &str,
    log: &Arc<Mutex<F>>,
) -> Result<NativeEngineInstallResult>
where
    F: FnMut(String) + Send + 'static,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;
    std::fs::create_dir_all(prefix.join("tmp"))?;

    if !has_tool(prefix, "node") || !has_tool(prefix, "npm") {
        if let Ok(mut cb) = log.lock() {
            cb("Installing native Bionic nodejs-lts + git runtime...".to_string());
        }
        ensure_pkg_prereqs(
            prefix,
            target_pkg,
            &["dash", "ca-certificates", "git", "nodejs-lts"],
            log,
        )
        .await?;
    }

    let npm_bin = find_tool(prefix, "npm")
        .ok_or_else(|| anyhow!("npm binary not found after installing nodejs-lts"))?;
    let root = engine_home_root(prefix, spec.id);
    std::fs::create_dir_all(&root)?;
    let pkg_spec = format!("{}@latest", spec.npm_pkg);
    if let Ok(mut cb) = log.lock() {
        cb(format!("Running npm install {pkg_spec} into {}...", root.display()));
    }
    let env = build_child_env(prefix);
    let root_str = root.to_string_lossy().to_string();
    run_cmd_streamed(
        &npm_bin,
        &[
            "install",
            "--prefix",
            &root_str,
            "--no-audit",
            "--no-fund",
            "--ignore-scripts",
            &pkg_spec,
        ],
        &root,
        &env,
        log,
    )
    .await?;

    let (version, entry_rel) = find_npm_bin_entry(&root, spec.npm_pkg, spec.bin_name)?;
    let wrapper = write_npm_engine_wrapper(prefix, target_pkg, spec.id, spec.bin_name, &entry_rel)?;
    write_meta(
        prefix,
        spec.id,
        &NativeEngineMeta {
            version: version.clone(),
            sha256: None,
            entry: Some(entry_rel),
        },
    )?;
    if let Ok(mut cb) = log.lock() {
        cb(format!("{} {version} ready at {}", spec.name, wrapper.display()));
    }
    Ok(NativeEngineInstallResult {
        id: spec.id.into(),
        version,
        sha256: None,
        wrapper_path: wrapper.to_string_lossy().to_string(),
        detail: format!("Installed {} via native Node.js 24 LTS.", spec.npm_pkg),
    })
}

async fn install_hermes_native<F>(
    prefix: &Path,
    target_pkg: &str,
    log: &Arc<Mutex<F>>,
) -> Result<NativeEngineInstallResult>
where
    F: FnMut(String) + Send + 'static,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;
    std::fs::create_dir_all(prefix.join("tmp"))?;

    if !has_tool(prefix, "python3") || !has_tool(prefix, "uv") || !has_tool(prefix, "git") {
        if let Ok(mut cb) = log.lock() {
            cb("Installing native Bionic python + uv + git runtime...".to_string());
        }
        ensure_pkg_prereqs(
            prefix,
            target_pkg,
            &["dash", "ca-certificates", "git", "python", "uv"],
            log,
        )
        .await?;
    }

    let uv_bin = find_tool(prefix, "uv").ok_or_else(|| anyhow!("uv binary not found"))?;
    let root = engine_home_root(prefix, "hermes");
    let venv = root.join("venv");
    std::fs::create_dir_all(&root)?;
    let env = build_child_env(prefix);

    let venv_str = venv.to_string_lossy().to_string();
    if !venv.join("bin/python").exists() {
        if let Ok(mut cb) = log.lock() {
            cb("Creating isolated Hermes Python venv...".to_string());
        }
        run_cmd_streamed(&uv_bin, &["venv", &venv_str], &root, &env, log).await?;
    }

    let venv_py = venv.join("bin/python").to_string_lossy().to_string();
    if let Ok(mut cb) = log.lock() {
        cb("Installing hermes-agent via uv pip...".to_string());
    }
    let pip_res = run_cmd_streamed(
        &uv_bin,
        &["pip", "install", "--python", &venv_py, "--upgrade", "hermes-agent"],
        &root,
        &env,
        log,
    )
    .await;
    if pip_res.is_err() {
        if let Ok(mut cb) = log.lock() {
            cb("PyPI install failed, trying NousResearch/hermes-agent git source...".to_string());
        }
        run_cmd_streamed(
            &uv_bin,
            &[
                "pip",
                "install",
                "--python",
                &venv_py,
                "git+https://github.com/NousResearch/hermes-agent.git",
            ],
            &root,
            &env,
            log,
        )
        .await?;
    }

    let version = std::process::Command::new(venv.join("bin/python"))
        .args([
            "-c",
            "import importlib.metadata as m; print(m.version('hermes-agent'))",
        ])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "installed".into());

    let wrapper = write_hermes_wrapper(prefix, target_pkg)?;
    write_meta(
        prefix,
        "hermes",
        &NativeEngineMeta {
            version: version.clone(),
            sha256: None,
            entry: None,
        },
    )?;
    if let Ok(mut cb) = log.lock() {
        cb(format!("Hermes Agent {version} ready at {}", wrapper.display()));
    }
    Ok(NativeEngineInstallResult {
        id: "hermes".into(),
        version,
        sha256: None,
        wrapper_path: wrapper.to_string_lossy().to_string(),
        detail: "Installed hermes-agent in isolated Python + uv venv.".into(),
    })
}

async fn install_zcode_native<F>(
    prefix: &Path,
    target_pkg: &str,
    log: &Arc<Mutex<F>>,
) -> Result<NativeEngineInstallResult>
where
    F: FnMut(String) + Send + 'static,
{
    bootstrap_prefix(prefix, target_pkg)?;
    ensure_dns_files(prefix)?;
    std::fs::create_dir_all(prefix.join("tmp"))?;

    if !has_tool(prefix, "node") || !has_tool(prefix, "npm") || !has_tool(prefix, "git") {
        if let Ok(mut cb) = log.lock() {
            cb("Installing native Bionic nodejs-lts + git runtime...".to_string());
        }
        ensure_pkg_prereqs(
            prefix,
            target_pkg,
            &["dash", "ca-certificates", "git", "nodejs-lts"],
            log,
        )
        .await?;
    }

    let root = engine_home_root(prefix, "zcode");
    let src_dir = root.join("src");
    let tools_dir = root.join("tools");
    std::fs::create_dir_all(&root)?;
    let env = build_child_env(prefix);

    let pnpm_bin = if let Some(p) = find_tool(prefix, "pnpm") {
        p
    } else {
        std::fs::create_dir_all(&tools_dir)?;
        let npm_bin = find_tool(prefix, "npm").ok_or_else(|| anyhow!("npm not found"))?;
        if let Ok(mut cb) = log.lock() {
            cb("Installing pnpm into ~/.local/share/zcode/tools...".to_string());
        }
        let tools_str = tools_dir.to_string_lossy().to_string();
        run_cmd_streamed(
            &npm_bin,
            &["install", "--prefix", &tools_str, "--no-audit", "--no-fund", "pnpm"],
            &tools_dir,
            &env,
            log,
        )
        .await?;
        tools_dir.join("node_modules/.bin/pnpm")
    };

    let git_bin = find_tool(prefix, "git").ok_or_else(|| anyhow!("git not found"))?;
    if !src_dir.join(".git").exists() {
        if let Ok(mut cb) = log.lock() {
            cb("Cloning zai-org/ZCode (shallow)...".to_string());
        }
        let src_str = src_dir.to_string_lossy().to_string();
        run_cmd_streamed(
            &git_bin,
            &[
                "clone",
                "--depth=1",
                "https://github.com/zai-org/ZCode.git",
                &src_str,
            ],
            &root,
            &env,
            log,
        )
        .await?;
    } else {
        if let Ok(mut cb) = log.lock() {
            cb("Updating zai-org/ZCode checkout...".to_string());
        }
        run_cmd_streamed(&git_bin, &["pull", "--ff-only"], &src_dir, &env, log).await?;
    }

    if let Ok(mut cb) = log.lock() {
        cb("Installing ZCode workspace dependencies via pnpm...".to_string());
    }
    run_cmd_streamed(
        &pnpm_bin,
        &["install", "--ignore-scripts"],
        &src_dir,
        &env,
        log,
    )
    .await?;
    if let Ok(mut cb) = log.lock() {
        cb("Building @zcode/cli...".to_string());
    }
    run_cmd_streamed(
        &pnpm_bin,
        &["--filter", "@zcode/cli...", "build"],
        &src_dir,
        &env,
        log,
    )
    .await?;

    let entry = src_dir.join("apps/zcode-cli/packages/cli/dist/zcode.cjs");
    if !entry.exists() {
        return Err(anyhow!(
            "ZCode build succeeded but {} was not produced",
            entry.display()
        ));
    }
    let version = std::fs::read_to_string(src_dir.join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("version").and_then(|s| s.as_str()).map(String::from))
        .unwrap_or_else(|| "git".into());

    let wrapper = write_zcode_wrapper(prefix, target_pkg)?;
    write_meta(
        prefix,
        "zcode",
        &NativeEngineMeta {
            version: version.clone(),
            sha256: None,
            entry: Some("src/apps/zcode-cli/packages/cli/dist/zcode.cjs".into()),
        },
    )?;
    if let Ok(mut cb) = log.lock() {
        cb(format!("ZCode {version} ready at {}", wrapper.display()));
    }
    Ok(NativeEngineInstallResult {
        id: "zcode".into(),
        version,
        sha256: None,
        wrapper_path: wrapper.to_string_lossy().to_string(),
        detail: "Built @zcode/cli natively from zai-org/ZCode.".into(),
    })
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
        "kilo" => {
            let l2 = Arc::clone(&log);
            install_kilo_native(prefix, target_pkg, None, None, None, move |s| {
                if let Ok(mut cb) = l2.lock() {
                    cb(s);
                }
            })
            .await
        }
        "muse" => {
            let l2 = Arc::clone(&log);
            let res = crate::muse_native::install_official_muse_native(
                prefix,
                target_pkg,
                None,
                move |s| {
                    if let Ok(mut cb) = l2.lock() {
                        cb(s);
                    }
                },
            )
            .await?;
            Ok(NativeEngineInstallResult {
                id: "muse".into(),
                version: res.version,
                sha256: Some(res.sha256),
                wrapper_path: res.wrapper_path,
                detail: "Installed official Muse Code ARM64 binary (verified against Meta's manifest).".into(),
            })
        }
        "hermes" => install_hermes_native(prefix, target_pkg, &log).await,
        "zcode" => install_zcode_native(prefix, target_pkg, &log).await,
        other => {
            if let Some(spec) = NPM_ENGINES.iter().find(|s| s.id == other) {
                install_npm_engine_native(spec, prefix, target_pkg, &log).await
            } else {
                Err(anyhow!("unknown native engine id: `{other}`"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefix::DEFAULT_SAISOE_PKG;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tokio::net::TcpListener;

    #[test]
    fn inspect_all_native_engines_returns_13_engines() {
        let tmp = tempfile::tempdir().unwrap();
        let list = inspect_all_native_engines(tmp.path());
        assert_eq!(list.len(), 13);
        let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "claude", "opencode", "agy", "codex", "kilo", "qwen", "kimi", "minimax",
                "deepseek", "openclaw", "hermes", "zcode", "muse"
            ]
        );
        for e in &list {
            assert!(is_known_engine_id(&e.id));
            assert!(!e.default_command.is_empty());
            assert!(!e.tui_command.is_empty());
        }
    }

    #[test]
    fn writes_valid_wrappers_for_new_engines() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = "id.volvasight.saisoecode".to_string();

        let kilo = write_kilo_wrapper(tmp.path(), &pkg).unwrap();
        let kilo_s = std::fs::read_to_string(kilo).unwrap();
        assert!(kilo_s.contains("unset LD_PRELOAD"));
        assert!(kilo_s.contains(".local/share/kilo/current"));

        let qwen = write_npm_engine_wrapper(
            tmp.path(),
            &pkg,
            "qwen",
            "qwen",
            "node_modules/@qwen-code/qwen-code/cli-entry.js",
        )
        .unwrap();
        let qwen_s = std::fs::read_to_string(qwen).unwrap();
        assert!(qwen_s.contains("NODE_EXTRA_CA_CERTS"));
        assert!(qwen_s.contains("node_modules/@qwen-code/qwen-code/cli-entry.js"));

        let hermes = write_hermes_wrapper(tmp.path(), &pkg).unwrap();
        let hermes_s = std::fs::read_to_string(hermes).unwrap();
        assert!(hermes_s.contains("HERMES_HOME"));
        assert!(hermes_s.contains("venv/bin/hermes"));

        let zcode = write_zcode_wrapper(tmp.path(), &pkg).unwrap();
        let zcode_s = std::fs::read_to_string(zcode).unwrap();
        assert!(zcode_s.contains("src/apps/zcode-cli/packages/cli/dist/zcode.cjs"));
    }

    #[tokio::test]
    async fn installs_and_verifies_official_kilo_from_mock_server() {
        let payload = b"#!/bin/sh\necho kilo-mock\n";
        let mut tar_buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut tar_buf, Compression::default());
            let mut tar = tar::Builder::new(enc);
            let mut hdr = tar::Header::new_gnu();
            hdr.set_path("bin/kilo").unwrap();
            hdr.set_size(payload.len() as u64);
            hdr.set_mode(0o755);
            hdr.set_cksum();
            tar.append(&hdr, &payload[..]).unwrap();
            tar.into_inner().unwrap().finish().unwrap();
        }
        let sha = hex::encode(Sha256::digest(&tar_buf));
        let sums = format!("{sha}  kilo-linux-arm64-musl.tar.gz\n");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tar_clone = tar_buf.clone();
        let sums_clone = sums.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf)
                    .await
                    .unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                if first.contains("/latest") {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: /releases/tag/v7.11.3\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if first.contains("SHA256SUMS") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sums_clone.len(),
                        sums_clone
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        tar_clone.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&tar_clone).await;
                }
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let base = format!("http://{addr}/releases");
        let mut logs = Vec::new();
        let res = install_kilo_native(
            tmp.path(),
            "id.volvasight.saisoecode",
            Some("kilo-linux-arm64-musl.tar.gz"),
            Some(&base),
            None,
            |l| logs.push(l),
        )
        .await
        .unwrap();
        let _ = srv.await;

        assert_eq!(res.version, "7.11.3");
        assert_eq!(res.sha256.as_deref(), Some(sha.as_str()));
        assert!(tmp.path().join("bin/kilo").exists());
        let statuses = inspect_all_native_engines(tmp.path());
        let kilo = statuses.iter().find(|e| e.id == "kilo").unwrap();
        assert!(kilo.installed);
        assert_eq!(kilo.version.as_deref(), Some("7.11.3"));
    }

    #[test]
    fn npm_and_hermes_wrappers_route_shell_through_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        let w = write_npm_engine_wrapper(prefix, DEFAULT_SAISOE_PKG, "qwen", "qwen", "dist/cli.js").unwrap();
        let text = std::fs::read_to_string(&w).unwrap();
        assert!(text.contains("export SHELL=\"$PREFIX_DIR/bin/saisoe/bash\""));
        assert!(text.contains("BASH_ENV"));
        assert!(prefix.join("bin/saisoe/bash").exists());
        let h = write_hermes_wrapper(prefix, DEFAULT_SAISOE_PKG).unwrap();
        let text = std::fs::read_to_string(&h).unwrap();
        assert!(text.contains("export SHELL=\"$PREFIX_DIR/bin/saisoe/bash\""));
    }

    #[test]
    fn refresh_all_rewrites_our_wrappers_only() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        // Foreign wrapper: untouched.
        std::fs::write(prefix.join("bin/hermes"), "#!/bin/sh\necho foreign\n").unwrap();
        // Ours but stale (no SHELL line): refreshed.
        write_zcode_wrapper(prefix, DEFAULT_SAISOE_PKG).unwrap();
        std::fs::write(prefix.join("bin/zcode"), "# [SaIsoE Code] stale\n").unwrap();
        let n = refresh_all_engine_wrappers(prefix, DEFAULT_SAISOE_PKG);
        assert_eq!(n, 1);
        assert!(std::fs::read_to_string(prefix.join("bin/hermes")).unwrap().contains("foreign"));
        assert!(std::fs::read_to_string(prefix.join("bin/zcode")).unwrap().contains("bin/saisoe/bash"));
    }
}
