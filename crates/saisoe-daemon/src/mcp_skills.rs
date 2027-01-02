//! MCP servers + Skills shared by every engine (Settings → MCP / Skills).
//!
//! Install once, every engine uses it: the daemon stores the server/skill
//! registry, merges enabled MCP servers into each engine's own config file
//! (preserving the user's own entries and the built-in saisoe-ctl), and
//! spreads enabled skills into each engine's skills folder.
//!
//! Secrets: MCP env/header values never enter the registry JSON or, where
//! the engine supports it, the engine config. Values live in the daemon
//! secrets map under `MCPENV_<id>__<NAME>` / `MCPHDR_<id>__<NAME>` (the UI
//! also saves them to the Android KeyStore vault, so they return as daemon
//! env on restart). Engine configs reference them by environment name and
//! `child_env` injects the values into engine processes. Where an engine
//! has no env reference for a value, the config file is written 0600 and
//! the UI/README say so.
//!
//! Engine support is only claimed where the config format is known from the
//! engine's documented config (the same files the 9router preset writes).
//! Engines without a proven format are reported as unsupported in the UI
//! instead of being guessed at.

use crate::nine_router::{
    join_toml, normalized_header, object_entry, read_json_object, split_toml, toml_string,
    write_json_object, write_private_file,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SETTING_MCP_SERVERS: &str = "mcp_servers_v1";
pub const SETTING_MCP_MANAGED: &str = "mcp_managed_names_v1";
pub const ENV_SECRET_PREFIX: &str = "MCPENV_";
pub const HDR_SECRET_PREFIX: &str = "MCPHDR_";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpServer {
    pub id: String,
    pub name: String,
    /// "stdio" | "http"
    pub transport: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Env var names only; values are secrets (see module docs).
    #[serde(default)]
    pub env_names: Vec<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub header_names: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

pub fn env_secret_key(server_id: &str, name: &str) -> String {
    format!("{ENV_SECRET_PREFIX}{server_id}__{name}")
}
pub fn hdr_secret_key(server_id: &str, name: &str) -> String {
    format!("{HDR_SECRET_PREFIX}{server_id}__{name}")
}

/// Valid server/skill identifier: lowercase letters, digits, `-`, `_`.
pub fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !s.starts_with(['-', '_'])
}

pub fn valid_env_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && !s.chars().next().is_some_and(|c| c.is_ascii_digit())
}

pub fn validate_server(s: &McpServer) -> Result<(), String> {
    if !valid_slug(&s.id) {
        return Err("server id must be lowercase letters, digits, - or _".into());
    }
    if s.name.trim().is_empty() {
        return Err("server name is required".into());
    }
    match s.transport.as_str() {
        "stdio" => {
            if s.command.trim().is_empty() {
                return Err("stdio server needs a command".into());
            }
        }
        "http" => {
            if !(s.url.starts_with("http://") || s.url.starts_with("https://")) {
                return Err("http server needs an http(s) URL".into());
            }
        }
        other => return Err(format!("unknown transport {other}")),
    }
    for n in &s.env_names {
        if !valid_env_name(n) {
            return Err(format!("invalid env var name {n}"));
        }
    }
    for n in &s.header_names {
        if n.trim().is_empty() || n.contains([':', '\n', '\r']) {
            return Err(format!("invalid header name {n}"));
        }
    }
    Ok(())
}

/// One-click MCP presets (Settings → MCP). Commands/URLs are the
/// providers' official ones, verified 2026-12-28; nothing third-party is
/// bundled into the APK, presets only point at the official package or
/// hosted endpoint. Keys go through the vault like any MCP secret.
#[derive(Debug, Clone, Serialize)]
pub struct McpPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub transport: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub url: &'static str,
    /// Env var that receives the key (stdio), empty when none.
    pub key_env: &'static str,
    /// Header that receives the key (http), empty when none.
    pub key_header: &'static str,
    /// Prefix stored with the key value, e.g. "Bearer ".
    pub key_prefix: &'static str,
    pub key_label: &'static str,
    pub key_required: bool,
    /// Runtime binary needed on the phone ("npx", "uvx", "" for hosted).
    pub runtime: &'static str,
    /// Packages-tab package that provides the runtime.
    pub runtime_package: &'static str,
    pub note: &'static str,
}

pub const MCP_PRESETS: &[McpPreset] = &[
    McpPreset {
        id: "context7", name: "Context7",
        description: "Up-to-date library documentation and code examples (Upstash).",
        transport: "http", command: "", args: &[],
        url: "https://mcp.context7.com/mcp",
        key_env: "", key_header: "Authorization", key_prefix: "Bearer ",
        key_label: "Context7 API key (optional, higher limits)", key_required: false,
        runtime: "", runtime_package: "",
        note: "Hosted by Upstash; no local runtime needed.",
    },
    McpPreset {
        id: "github", name: "GitHub",
        description: "Repos, issues, pull requests and Actions via GitHub's official MCP server.",
        transport: "http", command: "", args: &[],
        url: "https://api.githubcopilot.com/mcp/",
        key_env: "", key_header: "Authorization", key_prefix: "Bearer ",
        key_label: "GitHub personal access token", key_required: true,
        runtime: "", runtime_package: "",
        note: "Hosted by GitHub; needs a PAT (fine-grained, least privilege).",
    },
    McpPreset {
        id: "tavily", name: "Tavily Search",
        description: "Web search, extract, map and crawl (Tavily).",
        transport: "http", command: "", args: &[],
        url: "https://mcp.tavily.com/mcp",
        key_env: "", key_header: "Authorization", key_prefix: "Bearer ",
        key_label: "Tavily API key", key_required: true,
        runtime: "", runtime_package: "",
        note: "Hosted by Tavily; free tier key from tavily.com.",
    },
    McpPreset {
        id: "fetch", name: "Fetch",
        description: "Fetch a URL and convert it to readable text.",
        transport: "stdio", command: "saisoe-mcp-fetch", args: &[],
        url: "", key_env: "", key_header: "", key_prefix: "",
        key_label: "", key_required: false,
        runtime: "node", runtime_package: "nodejs-lts",
        note: "Built-in Node implementation: the official Python reference server cannot install on Android (readabilipy -> lxml and pydantic-core have no Android wheels and fail to build from source in the prefix).",
    },
    McpPreset {
        id: "sequential-thinking", name: "Sequential Thinking",
        description: "Structured step-by-step reasoning (MCP reference server).",
        transport: "stdio", command: "saisoe-mcp-sequential-thinking", args: &[],
        url: "", key_env: "", key_header: "", key_prefix: "",
        key_label: "", key_required: false,
        runtime: "npm", runtime_package: "npm",
        note: "Official reference server, installed once into the prefix and run with node directly (npx cache bins lose their exec bit on Android: Permission denied).",
    },
    McpPreset {
        id: "memory", name: "Memory",
        description: "Knowledge-graph persistent memory (MCP reference server).",
        transport: "stdio", command: "saisoe-mcp-memory", args: &[],
        url: "", key_env: "", key_header: "", key_prefix: "",
        key_label: "", key_required: false,
        runtime: "npm", runtime_package: "npm",
        note: "Official reference server, installed once into the prefix and run with node directly (npx cache bins lose their exec bit on Android: Permission denied). Graph stored in ~/.saisoe-memory.json.",
    },
    McpPreset {
        id: "sqlite", name: "SQLite",
        description: "Query and explore a SQLite database file.",
        transport: "stdio", command: "saisoe-mcp-sqlite", args: &["--db-path", "saisoe.db"],
        url: "", key_env: "", key_header: "", key_prefix: "",
        key_label: "", key_required: false,
        runtime: "node", runtime_package: "nodejs-lts",
        note: "Built-in Node implementation over the prefix sqlite3 CLI (install the sqlite package too): the archived Python reference server cannot install on Android (pydantic-core has no Android wheel). Db path is relative to the engine working directory — edit args after installing to point at your database.",
    },
    McpPreset {
        id: "saisoe-browser", name: "SaIsoE Browser (built-in)",
        description: "Built-in agent browser: open pages, read text, click, type and screenshot in the phone WebView. Already available to every engine through saisoe-ctl browser_* tools — nothing to install.",
        transport: "builtin", command: "", args: &[],
        url: "", key_env: "", key_header: "", key_prefix: "",
        key_label: "", key_required: false,
        runtime: "", runtime_package: "",
        note: "Built in via saisoe-ctl; see Settings → Browser. Filesystem needs no preset either: saisoe-ctl already covers sessions, board and diff, and engines have their own file tools.",
    },
];

/// Is a runtime binary present in the prefix (or PATH)?
pub fn runtime_available(prefix: &Path, runtime: &str) -> bool {
    if runtime.is_empty() {
        return true;
    }
    if prefix.join("bin").join(runtime).exists() {
        return true;
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(runtime).exists()))
        .unwrap_or(false)
}

/// Stdio presets that cannot run the upstream way on Android, and the
/// wrapper command each is registered with instead:
///
/// - Fetch / SQLite: the official Python reference servers depend on
///   native packages (lxml via readabilipy, pydantic-core) with no
///   Android wheels; uvx tries to build them from source in the prefix
///   and fails (no libxml2 dev). A small built-in Node implementation
///   ships in the daemon and is written into the prefix.
/// - Memory / Sequential Thinking: official TypeScript reference
///   servers, but `npx` cache bins lose their exec bit on Android
///   ("mcp-server-memory: Permission denied", exit 126). The wrapper
///   installs the package once into the prefix (`npm install -g`) and
///   runs `node dist/index.js` directly, never exec-ing a cache bin.
pub const PRESET_WRAPPERS: &[(&str, &str)] = &[
    ("fetch", "saisoe-mcp-fetch"),
    ("memory", "saisoe-mcp-memory"),
    ("sequential-thinking", "saisoe-mcp-sequential-thinking"),
    ("sqlite", "saisoe-mcp-sqlite"),
];

/// Rewrites registry entries installed from the old preset commands
/// (uvx/npx forms) to the wrapper commands. Only exact old preset
/// shapes are touched; user-customised entries keep their command.
/// Returns true when something changed (caller persists + re-syncs).
pub fn migrate_preset_servers(servers: &mut [McpServer]) -> bool {
    let mut changed = false;
    for s in servers.iter_mut() {
        let wrapper = match (s.id.as_str(), s.command.as_str()) {
            ("fetch", "uvx") if s.args.iter().any(|a| a == "mcp-server-fetch") => {
                Some("saisoe-mcp-fetch")
            }
            ("sqlite", "uvx") if s.args.iter().any(|a| a == "mcp-server-sqlite") => {
                Some("saisoe-mcp-sqlite")
            }
            ("memory", "npx")
                if s.args
                    .iter()
                    .any(|a| a == "@modelcontextprotocol/server-memory") =>
            {
                Some("saisoe-mcp-memory")
            }
            ("sequential-thinking", "npx")
                if s.args
                    .iter()
                    .any(|a| a == "@modelcontextprotocol/server-sequential-thinking") =>
            {
                Some("saisoe-mcp-sequential-thinking")
            }
            _ => None,
        };
        if let Some(wrapper) = wrapper {
            s.command = wrapper.to_string();
            // Keep user args (e.g. sqlite --db-path) minus the package
            // name / npx flags that only made sense for the old command.
            s.args.retain(|a| {
                !matches!(
                    a.as_str(),
                    "mcp-server-fetch"
                        | "mcp-server-sqlite"
                        | "@modelcontextprotocol/server-memory"
                        | "@modelcontextprotocol/server-sequential-thinking"
                        | "-y"
                )
            });
            changed = true;
        }
    }
    changed
}

const MCP_PRESETS_JS: &str = include_str!("mcp_presets.js");

fn write_exec(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, content).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Writes the stdio preset wrappers + built-in Node MCP script into the
/// prefix. Idempotent; called on daemon start, preset install and MCP
/// test so app updates reach already-installed presets.
pub fn write_mcp_preset_wrappers(prefix: &Path) -> Result<(), String> {
    let lib_dir = prefix.join("lib/saisoe");
    std::fs::create_dir_all(&lib_dir).map_err(|e| e.to_string())?;
    std::fs::write(lib_dir.join("mcp-presets.js"), MCP_PRESETS_JS).map_err(|e| e.to_string())?;
    let sh = "#!/system/bin/sh\n# [SaIsoE Code] MCP preset wrapper\n";
    // Prefix node/npm have the Termux openssl.cnf path compiled in
    // (unreachable here); set OPENSSL_CONF explicitly instead of
    // relying on whatever env the spawning engine happened to pass.
    saisoe_box::ensure_openssl_config(prefix);
    let ssl = "if [ -r \"$PREFIX_DIR/etc/tls/openssl.cnf\" ]; then export OPENSSL_CONF=\"$PREFIX_DIR/etc/tls/openssl.cnf\"; elif [ -z \"${OPENSSL_CONF:-}\" ] || [ ! -r \"${OPENSSL_CONF:-}\" ]; then export OPENSSL_CONF=/dev/null; fi\n\
             if [ -r \"$PREFIX_DIR/etc/tls/cert.pem\" ]; then export SSL_CERT_FILE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export GIT_SSL_CAINFO=\"$PREFIX_DIR/etc/tls/cert.pem\"; export CURL_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export REQUESTS_CA_BUNDLE=\"$PREFIX_DIR/etc/tls/cert.pem\"; export NODE_EXTRA_CA_CERTS=\"$PREFIX_DIR/etc/tls/cert.pem\"; fi\n\
             export GIT_CONFIG_NOSYSTEM=1\n\
             export GIT_CONFIG_SYSTEM=\"$PREFIX_DIR/etc/gitconfig\"\n\
             if [ -n \"${HOME:-}\" ]; then export GIT_CONFIG_GLOBAL=\"$HOME/.gitconfig\"; fi\n\
             export GIT_EXEC_PATH=\"$PREFIX_DIR/libexec/git-core\"\n\
             export GIT_TEMPLATE_DIR=\"$PREFIX_DIR/share/git-core/templates\"\n";
    for mode in ["fetch", "sqlite"] {
        let script = format!(
            "{sh}PREFIX_DIR=\"${{PREFIX:-$(cd \"$(dirname \"$0\")/..\" 2>/dev/null && pwd)}}\"\n\
             export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n\
             {ssl}\
             exec \"$PREFIX_DIR/bin/node\" \"$PREFIX_DIR/lib/saisoe/mcp-presets.js\" {mode} \"$@\"\n"
        );
        write_exec(&prefix.join(format!("bin/saisoe-mcp-{mode}")), &script)?;
    }
    for (mode, pkg) in [
        ("memory", "@modelcontextprotocol/server-memory"),
        (
            "sequential-thinking",
            "@modelcontextprotocol/server-sequential-thinking",
        ),
    ] {
        let script = format!(
            "{sh}PREFIX_DIR=\"${{PREFIX:-$(cd \"$(dirname \"$0\")/..\" 2>/dev/null && pwd)}}\"\n\
             export LD_LIBRARY_PATH=\"$PREFIX_DIR/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\n\
             {ssl}\
             ENTRY=\"$PREFIX_DIR/lib/node_modules/{pkg}/dist/index.js\"\n\
             if [ ! -f \"$ENTRY\" ]; then\n\
             \x20 \"$PREFIX_DIR/bin/npm\" install -g --ignore-scripts --no-audit --no-fund {pkg} >&2 || exit 1\n\
             fi\n\
             exec \"$PREFIX_DIR/bin/node\" \"$ENTRY\" \"$@\"\n"
        );
        let script = if mode == "memory" {
            script.replace(
                "exec \"$PREFIX_DIR/bin/node\"",
                "export MEMORY_FILE_PATH=\"${MEMORY_FILE_PATH:-$HOME/.saisoe-memory.json}\"\nexec \"$PREFIX_DIR/bin/node\"",
            )
        } else {
            script
        };
        write_exec(&prefix.join(format!("bin/saisoe-mcp-{mode}")), &script)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineSupport {
    pub id: &'static str,
    pub label: &'static str,
    pub mcp: bool,
    pub skills: bool,
    pub note: &'static str,
}

/// Per-engine MCP/skills support. Only formats known from the engine's own
/// documented config are marked supported; the rest are shown in the UI as
/// not yet supported rather than guessed.
pub const ENGINE_SUPPORT: &[EngineSupport] = &[
    EngineSupport {
        id: "claude",
        label: "Claude Code",
        mcp: true,
        skills: true,
        note: "~/.claude.json mcpServers, ~/.claude/skills",
    },
    EngineSupport {
        id: "codex",
        label: "Codex CLI",
        mcp: true,
        skills: true,
        note: "~/.codex/config.toml [mcp_servers], ~/.codex/skills",
    },
    EngineSupport {
        id: "opencode",
        label: "OpenCode",
        mcp: true,
        skills: true,
        note: "opencode.json mcp, ~/.config/opencode/skills",
    },
    EngineSupport {
        id: "agy",
        label: "AGY CLI",
        mcp: true,
        skills: false,
        note: "~/.gemini/config/mcp_config.json mcpServers; skills folder not yet proven",
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct SyncResult {
    pub engine: String,
    pub ok: bool,
    pub detail: String,
}

/// Global instruction files each engine reads on its own (including TUI
/// sessions the daemon does not drive).
const BROWSER_INSTRUCTION_FILES: &[(&str, &str)] = &[
    ("claude", ".claude/CLAUDE.md"),
    ("codex", ".codex/AGENTS.md"),
    ("opencode", ".config/opencode/AGENTS.md"),
    ("agy", ".gemini/GEMINI.md"),
];

const BROWSER_BLOCK_START: &str = "<!-- saisoe-browser-first:start -->";
const BROWSER_BLOCK_END: &str = "<!-- saisoe-browser-first:end -->";

/// Upsert the browser-first rule as a managed marker block in each
/// engine's global instruction file, preserving user content outside the
/// markers. Idempotent; refreshed on daemon start.
pub fn sync_browser_instruction_files(home: &Path) -> Vec<SyncResult> {
    let block = format!(
        "{BROWSER_BLOCK_START}\n{}\n{BROWSER_BLOCK_END}",
        saisoe_agents::BROWSER_FIRST_INSTRUCTION
    );
    BROWSER_INSTRUCTION_FILES
        .iter()
        .map(|(engine, rel)| {
            let path = home.join(rel);
            let outcome = (|| -> Result<String, String> {
                let existing = std::fs::read_to_string(&path).unwrap_or_default();
                let updated = match (
                    existing.find(BROWSER_BLOCK_START),
                    existing.find(BROWSER_BLOCK_END),
                ) {
                    (Some(start), Some(end)) if end > start => {
                        let mut out = String::new();
                        out.push_str(&existing[..start]);
                        out.push_str(&block);
                        out.push_str(&existing[end + BROWSER_BLOCK_END.len()..]);
                        out
                    }
                    _ if existing.trim().is_empty() => format!("{block}\n"),
                    _ => format!("{}\n\n{block}\n", existing.trim_end()),
                };
                if updated != existing {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    std::fs::write(&path, &updated).map_err(|e| e.to_string())?;
                }
                Ok(path.display().to_string())
            })();
            sync_result(engine, outcome)
        })
        .collect()
}

fn sync_result(engine: &str, outcome: Result<String, String>) -> SyncResult {
    match outcome {
        Ok(detail) => SyncResult {
            engine: engine.into(),
            ok: true,
            detail,
        },
        Err(detail) => SyncResult {
            engine: engine.into(),
            ok: false,
            detail,
        },
    }
}

// ---- MCP config entries per engine ----

fn env_ref_map(names: &[String], style: &str) -> Value {
    let mut map = Map::new();
    for n in names {
        let v = match style {
            "opencode" => format!("{{env:{n}}}"),
            _ => format!("${{{n}}}"),
        };
        map.insert(n.clone(), Value::String(v));
    }
    Value::Object(map)
}

/// Claude / AGY style `mcpServers` entry. AGY does not expand
/// `${VAR}` in its config file, so for AGY the env/header references
/// are omitted entirely: the values are already in the AGY process
/// environment (child_env) and the MCP child inherits them. Writing
/// the literal `${NAME}` would override them with garbage.
fn mcp_servers_entry(s: &McpServer, http_url_key: &str, expand_env: bool) -> Value {
    if s.transport == "http" {
        let mut entry = json!({ http_url_key: s.url });
        if expand_env {
            entry["type"] = json!("http");
            entry["headers"] = env_ref_map(&s.header_names, "dollar");
        }
        entry
    } else {
        let mut entry = json!({ "command": s.command, "args": s.args });
        if expand_env {
            entry["env"] = env_ref_map(&s.env_names, "dollar");
        }
        entry
    }
}

fn sync_json_mcp_servers(
    path: &Path,
    servers: &[McpServer],
    managed_prev: &[String],
    http_url_key: &str,
    expand_env: bool,
) -> Result<String, String> {
    let mut root = read_json_object(path)?;
    let table = object_entry(&mut root, "mcpServers");
    for name in managed_prev {
        if !servers.iter().any(|s| &s.id == name) {
            table.remove(name);
        }
    }
    for s in servers {
        table.insert(s.id.clone(), mcp_servers_entry(s, http_url_key, expand_env));
    }
    if table.is_empty() {
        root.remove("mcpServers");
    }
    write_json_object(path, &root)
}

fn sync_opencode(
    home: &Path,
    servers: &[McpServer],
    managed_prev: &[String],
) -> Result<String, String> {
    let dir = home.join(".config/opencode");
    let path = if dir.join("opencode.jsonc").exists() {
        dir.join("opencode.jsonc")
    } else {
        dir.join("opencode.json")
    };
    let mut root = read_json_object(&path)?;
    let table = object_entry(&mut root, "mcp");
    for name in managed_prev {
        if !servers.iter().any(|s| &s.id == name) {
            table.remove(name);
        }
    }
    for s in servers {
        let entry = if s.transport == "http" {
            json!({
                "type": "remote",
                "url": s.url,
                "headers": env_ref_map(&s.header_names, "opencode"),
                "enabled": true,
            })
        } else {
            let mut command = vec![s.command.clone()];
            command.extend(s.args.iter().cloned());
            json!({
                "type": "local",
                "command": command,
                "environment": env_ref_map(&s.env_names, "opencode"),
                "enabled": true,
            })
        };
        table.insert(s.id.clone(), entry);
    }
    if table.is_empty() {
        root.remove("mcp");
    }
    write_json_object(&path, &root)
}

fn sync_codex(
    home: &Path,
    servers: &[McpServer],
    managed_prev: &[String],
) -> Result<String, String> {
    let path = home.join(".codex/config.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let (top, mut sections) = split_toml(&existing);
    let managed: Vec<String> = managed_prev
        .iter()
        .chain(servers.iter().map(|s| &s.id))
        .map(|id| format!("mcp_servers.{id}"))
        .collect();
    sections.retain(|(header, _)| !managed.contains(&normalized_header(header)));
    for s in servers {
        let mut body: Vec<String> = Vec::new();
        if s.transport == "http" {
            body.push(format!("url = {}", toml_string(&s.url)));
            if !s.header_names.is_empty() {
                let pairs: Vec<String> = s
                    .header_names
                    .iter()
                    .map(|h| format!("{} = {}", toml_string(h), toml_string(h)))
                    .collect();
                body.push(format!("env_http_headers = {{ {} }}", pairs.join(", ")));
            }
        } else {
            body.push(format!("command = {}", toml_string(&s.command)));
            let args: Vec<String> = s.args.iter().map(|a| toml_string(a)).collect();
            body.push(format!("args = [{}]", args.join(", ")));
            if !s.env_names.is_empty() {
                let vars: Vec<String> = s.env_names.iter().map(|n| toml_string(n)).collect();
                body.push(format!("env_vars = [{}]", vars.join(", ")));
            }
        }
        sections.push((format!("[mcp_servers.{}]", s.id), body));
    }
    write_private_file(&path, &join_toml(&top, &sections))?;
    Ok(format!("written {}", path.display()))
}

/// Merges enabled servers into every supported engine config under `home`,
/// removing previously managed entries that are no longer enabled. User
/// entries (including saisoe-ctl, which is registered per session, not in
/// these files) are preserved.
/// AGY reads MCP servers from `~/.gemini/config/mcp_config.json`
/// (global) — NOT from `antigravity-cli/settings.json`, which holds
/// CLI preferences and permission rules. Writing them to settings.json
/// (the old behaviour) meant AGY never loaded any of them, including
/// the built-in saisoe-ctl browser tools, which only existed as an
/// ACP `mcpServers` parameter AGY ignores (v1.4.27 phone report:
/// "tool browser_* tidak termuat"). The saisoe entry is always
/// written here; its env (SAISOE_DAEMON_URL/TOKEN/SESSION_ID) is
/// inherited from the AGY process environment, never written to disk.
/// Managed entries we previously wrote into settings.json are removed.
/// saisoe-ctl tool names, mirrored from saisoe-mcp's mcp_tools().
/// AGY eager-declares them as mcp_saisoe_<tool>.
pub(crate) const SAISOE_CTL_TOOLS: &[&str] = &[
    "saisoe_session_list",
    "saisoe_session_read",
    "saisoe_spawn_worker",
    "saisoe_handoff",
    "saisoe_send_message",
    "saisoe_wait",
    "saisoe_board_read",
    "saisoe_board_write",
    "saisoe_git_diff",
    "browser_open",
    "browser_text",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_screenshot",
    "browser_eval",
    "browser_close",
    "browser_status",
];

fn sync_agy(
    home: &Path,
    servers: &[McpServer],
    managed_prev: &[String],
    saisoe_ctl: Option<&Path>,
) -> Result<String, String> {
    // Clean the stale location first (best effort; user entries kept).
    let stale = home.join(".gemini/antigravity-cli/settings.json");
    if stale.is_file() {
        if let Ok(mut root) = read_json_object(&stale) {
            if let Some(table) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
                for name in managed_prev.iter().map(String::as_str).chain(["saisoe"]) {
                    table.remove(name);
                }
                if table.is_empty() {
                    root.remove("mcpServers");
                }
                let _ = write_json_object(&stale, &root);
            }
        }
    }
    let path = home.join(".gemini/config/mcp_config.json");
    let mut root = read_json_object(&path)?;
    let table = object_entry(&mut root, "mcpServers");
    for name in managed_prev {
        if !servers.iter().any(|s| &s.id == name) {
            table.remove(name);
        }
    }
    for s in servers {
        table.insert(s.id.clone(), mcp_servers_entry(s, "serverUrl", false));
    }
    if let Some(ctl) = saisoe_ctl {
        // Eager tools (Antigravity MCP docs): every saisoe tool is
        // declared up front as mcp_saisoe_<tool>, instead of lazy
        // discovery. This file is the ONLY registration path for AGY;
        // the ACP mcpServers parameter no longer carries saisoe-ctl.
        let tools: serde_json::Map<String, Value> = SAISOE_CTL_TOOLS
            .iter()
            .map(|name| (name.to_string(), json!({ "eager": true })))
            .collect();
        table.insert(
            "saisoe".to_string(),
            json!({
                "command": ctl.to_string_lossy(),
                "args": ["mcp"],
                "tools": Value::Object(tools),
            }),
        );
    }
    if table.is_empty() {
        root.remove("mcpServers");
    }
    write_json_object(&path, &root)
}

pub fn sync_mcp_configs(
    home: &Path,
    all_servers: &[McpServer],
    managed_prev: &[String],
    saisoe_ctl: Option<&Path>,
) -> Vec<SyncResult> {
    let enabled: Vec<McpServer> = all_servers.iter().filter(|s| s.enabled).cloned().collect();
    vec![
        sync_result(
            "claude",
            sync_json_mcp_servers(
                &home.join(".claude.json"),
                &enabled,
                managed_prev,
                "url",
                true,
            ),
        ),
        sync_result("codex", sync_codex(home, &enabled, managed_prev)),
        sync_result("opencode", sync_opencode(home, &enabled, managed_prev)),
        sync_result("agy", sync_agy(home, &enabled, managed_prev, saisoe_ctl)),
    ]
}

// ---- MCP connection test ----

#[derive(Debug, Clone, Serialize)]
pub struct McpTestResult {
    pub ok: bool,
    pub tools: Vec<String>,
    pub error: String,
}

fn parse_tools_list(body: &Value) -> Result<Vec<String>, String> {
    if let Some(err) = body.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP error");
        return Err(msg.to_string());
    }
    let tools = body
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
        .ok_or_else(|| "response has no tools list".to_string())?;
    Ok(tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect())
}

/// Parses a streamable-HTTP MCP response body: plain JSON or SSE `data:` lines.
fn parse_mcp_http_body(text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON response: {e}"));
    }
    let mut last: Option<Value> = None;
    for line in trimmed.lines() {
        if let Some(data) = line.trim().strip_prefix("data:") {
            if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                if v.get("result").is_some() || v.get("error").is_some() {
                    last = Some(v);
                }
            }
        }
    }
    last.ok_or_else(|| "no MCP response in body".to_string())
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": "2025-03-26",
        "capabilities": {},
        "clientInfo": { "name": "saisoe-code", "version": env!("CARGO_PKG_VERSION") }
    })
}

pub async fn test_mcp_server(
    server: &McpServer,
    env_values: &HashMap<String, String>,
    header_values: &HashMap<String, String>,
    home: &Path,
    prefix: &Path,
) -> McpTestResult {
    let outcome = if server.transport == "http" {
        test_http(server, header_values).await
    } else {
        test_stdio(server, env_values, home, prefix).await
    };
    match outcome {
        Ok(tools) => McpTestResult {
            ok: true,
            tools,
            error: String::new(),
        },
        Err(error) => McpTestResult {
            ok: false,
            tools: Vec::new(),
            error,
        },
    }
}

async fn test_http(
    server: &McpServer,
    header_values: &HashMap<String, String>,
) -> Result<Vec<String>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let mut session_id: Option<String> = None;
    let post = |body: Value, session: Option<String>| {
        let mut req = client
            .post(&server.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&body);
        for (k, v) in header_values {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = session {
            req = req.header("mcp-session-id", sid);
        }
        req.send()
    };
    let resp = post(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":initialize_params()}),
        None,
    )
    .await
    .map_err(|_| "could not reach the MCP server URL".to_string())?;
    if let Some(sid) = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
    {
        session_id = Some(sid.to_string());
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("initialize failed (HTTP {})", status.as_u16()));
    }
    let _ = parse_mcp_http_body(&text)?;
    let _ = post(
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        session_id.clone(),
    )
    .await;
    let resp = post(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        session_id,
    )
    .await
    .map_err(|_| "could not reach the MCP server URL".to_string())?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("tools/list failed (HTTP {})", status.as_u16()));
    }
    parse_tools_list(&parse_mcp_http_body(&text)?)
}

async fn test_stdio(
    server: &McpServer,
    env_values: &HashMap<String, String>,
    home: &Path,
    prefix: &Path,
) -> Result<Vec<String>, String> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut cmd = tokio::process::Command::new(&server.command);
    cmd.args(&server.args)
        .env("HOME", home)
        .env("PREFIX", prefix)
        .env(
            "PATH",
            format!(
                "{}:{}",
                prefix.join("bin").display(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
            ),
        )
        .env("LD_LIBRARY_PATH", prefix.join("lib"))
        .envs(saisoe_box::openssl_env(prefix))
        .envs(saisoe_box::git_env(prefix))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for (k, v) in env_values {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", server.command))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    async fn send(stdin: &mut tokio::process::ChildStdin, body: Value) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let mut text = body.to_string();
        text.push('\n');
        stdin
            .write_all(text.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())
    }
    // First start of a preset wrapper may install its npm package into
    // the prefix; give that room instead of failing the test at 20s.
    let deadline = Duration::from_secs(180);
    let run = async {
        send(
            &mut stdin,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":initialize_params()}),
        )
        .await?;
        read_rpc_response(&mut lines, 1).await?;
        send(
            &mut stdin,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await?;
        send(
            &mut stdin,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        )
        .await?;
        let body = read_rpc_response(&mut lines, 2).await?;
        parse_tools_list(&body)
    };
    let outcome = tokio::time::timeout(deadline, run)
        .await
        .map_err(|_| "MCP server did not answer within 180s".to_string())?;
    let _ = child.kill().await;
    outcome
}

async fn read_rpc_response(
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    want_id: i64,
) -> Result<Value, String> {
    loop {
        let line = lines
            .next_line()
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "MCP server closed stdout".to_string())?;
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue; // tolerate non-JSON log lines on stdout
        };
        if value.get("id").and_then(Value::as_i64) == Some(want_id) {
            if let Some(err) = value.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP error");
                return Err(msg.to_string());
            }
            return Ok(value);
        }
    }
}

include!(concat!(env!("OUT_DIR"), "/bundled_skills.rs"));

// ---- Skills ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillMeta {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Seeded from the skills bundled with the app (third_party/).
    #[serde(default)]
    pub bundled: bool,
    /// Tombstone for a deleted bundled skill: do not seed it again until
    /// the user restores bundled skills.
    #[serde(default)]
    pub deleted: bool,
}

pub fn skills_central_dir(home: &Path) -> PathBuf {
    home.join(".saisoe/skills")
}

fn skill_engine_dirs(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("claude", home.join(".claude/skills")),
        ("codex", home.join(".codex/skills")),
        ("opencode", home.join(".config/opencode/skills")),
    ]
}

/// Parses `name:` / `description:` from SKILL.md YAML frontmatter.
/// Handles plain, single/double-quoted (including multi-line), and block
/// scalars (`>`, `>-`, `>+`, `|`, `|-`, `|+`, optional indent indicator),
/// which real-world skills use for long descriptions.
pub fn parse_skill_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut description = None;
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (None, None);
    }
    let mut i = 1;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim();
        if t == "---" || t == "..." {
            break;
        }
        // Only top-level keys (no indentation) are ours.
        if line.starts_with([' ', '\t']) || t.is_empty() || t.starts_with('#') {
            i += 1;
            continue;
        }
        let Some((k, v)) = t.split_once(':') else {
            i += 1;
            continue;
        };
        let key = k.trim();
        if key != "name" && key != "description" {
            i += 1;
            continue;
        }
        let raw = v.trim();
        let (value, consumed) = parse_yaml_scalar(raw, &lines, i);
        i += consumed;
        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key {
            "name" => name = Some(value),
            _ => description = Some(value),
        }
    }
    (name, description)
}

/// Parses one YAML scalar starting at `lines[start]` (the part after
/// `key:` is `raw`). Returns the value and how many lines it consumed.
fn parse_yaml_scalar(raw: &str, lines: &[&str], start: usize) -> (String, usize) {
    // Block scalar: >, >-, >+, |, |-, |+ with optional indent digit,
    // optionally followed by a comment.
    let head = raw.split_whitespace().next().unwrap_or("");
    let mut chars = head.chars();
    if let Some(style) = chars.next().filter(|c| *c == '>' || *c == '|') {
        let rest: String = chars.collect();
        if rest
            .chars()
            .all(|c| c == '-' || c == '+' || c.is_ascii_digit())
        {
            let mut block: Vec<&str> = Vec::new();
            let mut j = start + 1;
            let mut indent: Option<usize> = None;
            while j < lines.len() {
                let l = lines[j];
                if l.trim() == "---" && indent.is_none() {
                    break;
                }
                if l.trim().is_empty() {
                    block.push("");
                    j += 1;
                    continue;
                }
                let ind = l.len() - l.trim_start().len();
                if ind == 0 {
                    break;
                }
                let base = *indent.get_or_insert(ind);
                if ind < base {
                    break;
                }
                block.push(&l[base.min(l.len())..]);
                j += 1;
            }
            while block.last().map(|l| l.is_empty()).unwrap_or(false) {
                block.pop();
            }
            let value = if style == '|' {
                block.join("\n")
            } else {
                // Folded: single newlines become spaces, blank lines
                // become newlines.
                let mut out = String::new();
                for (n, l) in block.iter().enumerate() {
                    if l.is_empty() {
                        out.push('\n');
                    } else {
                        if n > 0 && !out.ends_with('\n') {
                            out.push(' ');
                        }
                        out.push_str(l.trim());
                    }
                }
                out
            };
            return (value, j - start);
        }
    }
    // Quoted scalar, possibly spanning lines until the closing quote.
    if (raw.starts_with('"') && !(raw.len() > 1 && raw.ends_with('"')))
        || (raw.starts_with('\'') && !(raw.len() > 1 && raw.ends_with('\'')))
    {
        let quote = raw.chars().next().unwrap();
        let mut joined = raw.to_string();
        let mut j = start + 1;
        while j < lines.len() && !joined[1..].contains(quote) {
            joined.push(' ');
            joined.push_str(lines[j].trim());
            j += 1;
        }
        return (unquote_yaml(&joined), j - start);
    }
    if raw.starts_with('"') || raw.starts_with('\'') {
        return (unquote_yaml(raw), 1);
    }
    // Plain scalar; indented continuation lines fold in with spaces.
    let mut value = raw.to_string();
    let mut j = start + 1;
    while j < lines.len() {
        let l = lines[j];
        if l.trim().is_empty() || !l.starts_with([' ', '\t']) {
            break;
        }
        if !value.is_empty() {
            value.push(' ');
        }
        value.push_str(l.trim());
        j += 1;
    }
    (value, j - start)
}

fn unquote_yaml(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        t[1..t.len() - 1].replace("''", "'")
    } else {
        t.trim_matches(['"', '\'']).to_string()
    }
}

fn read_skill_meta_file(central: &Path) -> HashMap<String, SkillMeta> {
    let path = central.join(".saisoe-meta.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_skill_meta_file(central: &Path, meta: &HashMap<String, SkillMeta>) -> Result<(), String> {
    std::fs::create_dir_all(central).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    write_private_file(&central.join(".saisoe-meta.json"), &format!("{text}\n"))
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillStatus {
    pub name: String,
    pub description: String,
    pub source: String,
    pub enabled: bool,
    pub bundled: bool,
    pub engines: Vec<SyncResult>,
}

pub fn list_skills(home: &Path) -> Vec<SkillStatus> {
    let central = skills_central_dir(home);
    let meta = read_skill_meta_file(&central);
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&central) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if !path.join("SKILL.md").exists() {
            continue;
        }
        let mut m = meta.get(&name).cloned().unwrap_or(SkillMeta {
            name: name.clone(),
            description: String::new(),
            source: String::new(),
            enabled: true,
            bundled: false,
            deleted: false,
        });
        // Descriptions stored by older builds may be a raw block-scalar
        // indicator (">"); the SKILL.md on disk is the truth.
        if let Ok(text) = std::fs::read_to_string(path.join("SKILL.md")) {
            if let Some(desc) = parse_skill_frontmatter(&text).1 {
                if !desc.is_empty() {
                    m.description = desc;
                }
            }
        }
        let engines = skill_engine_dirs(home)
            .into_iter()
            .map(|(id, dir)| {
                let link = dir.join(&name);
                let spread = std::fs::read_link(&link)
                    .map(|t| t == path)
                    .unwrap_or(false);
                SyncResult {
                    engine: id.into(),
                    ok: spread == m.enabled,
                    detail: if spread {
                        "spread".into()
                    } else {
                        "not spread".into()
                    },
                }
            })
            .collect();
        out.push(SkillStatus {
            name,
            description: m.description,
            source: m.source,
            enabled: m.enabled,
            bundled: m.bundled,
            engines,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Spreads (enabled) or removes (disabled) one skill in every engine skills
/// folder. Only symlinks we created (pointing at the central copy) are
/// removed; a real folder the user placed there is left alone and reported.
pub fn spread_skill(home: &Path, name: &str, enabled: bool) -> Vec<SyncResult> {
    let central = skills_central_dir(home).join(name);
    skill_engine_dirs(home)
        .into_iter()
        .map(|(id, dir)| {
            let outcome = (|| -> Result<String, String> {
                let target = dir.join(name);
                if enabled {
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    if let Ok(existing) = std::fs::read_link(&target) {
                        if existing == central {
                            return Ok("already spread".into());
                        }
                        std::fs::remove_file(&target).map_err(|e| e.to_string())?;
                    } else if target.exists() {
                        return Err(format!(
                            "{} already exists and is not ours; left untouched",
                            target.display()
                        ));
                    }
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&central, &target).map_err(|e| e.to_string())?;
                    #[cfg(not(unix))]
                    copy_dir(&central, &target)?;
                    Ok(format!("spread to {}", target.display()))
                } else {
                    match std::fs::read_link(&target) {
                        Ok(existing) if existing == central => {
                            std::fs::remove_file(&target).map_err(|e| e.to_string())?;
                            Ok("removed".into())
                        }
                        Ok(_) => Ok("foreign symlink left untouched".into()),
                        Err(_) if target.exists() => Ok("user folder left untouched".into()),
                        Err(_) => Ok("not spread".into()),
                    }
                }
            })();
            sync_result(id, outcome)
        })
        .collect()
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

const MAX_SKILL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SKILL_FILES: usize = 2000;
/// A repo/zip may bundle many skills (e.g. skills/<name>/SKILL.md); the
/// staged tree as a whole may be larger than one skill.
const MAX_STAGED_BYTES: u64 = MAX_SKILL_BYTES * 4;
const MAX_SKILL_SCAN_DEPTH: usize = 6;
const MAX_SKILL_SCAN_DIRS: usize = 5000;
const MAX_SKILLS_PER_INSTALL: usize = 64;

/// Recursively finds skill roots (directories containing a SKILL.md) under
/// `staged`. A directory that is itself a skill is not descended into, so
/// files bundled inside a skill never register as extra skills. Symlinked
/// directories are not followed and VCS/dependency folders are skipped.
fn find_skill_roots(staged: &Path) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(staged.to_path_buf(), 0)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_SKILL_SCAN_DIRS {
            return Err("source has too many folders to scan for skills".into());
        }
        let skill_md = dir.join("SKILL.md");
        if std::fs::symlink_metadata(&skill_md)
            .map(|m| m.is_file())
            .unwrap_or(false)
        {
            roots.push(dir);
            continue;
        }
        if depth >= MAX_SKILL_SCAN_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let name = e.file_name().to_string_lossy().to_string();
                if is_dir && name != ".git" && name != "node_modules" {
                    Some(path)
                } else {
                    None
                }
            })
            .collect();
        children.sort();
        // Push reversed so roots come out in sorted order.
        for child in children.into_iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    roots.sort();
    Ok(roots)
}

/// Validates one skill tree: no symlinks, bounded size/count. Scripts inside
/// a skill are data only; nothing here ever executes them.
fn validate_skill_tree(root: &Path) -> Result<(), String> {
    let mut total: u64 = 0;
    let mut count = 0usize;
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path_is_symlink() {
            return Err(format!(
                "skill contains a symlink ({}); refused",
                entry.path().display()
            ));
        }
        if entry.file_type().is_file() {
            count += 1;
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            if count > MAX_SKILL_FILES || total > MAX_SKILL_BYTES {
                return Err("skill is too large (max 32 MB / 2000 files)".into());
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct SkippedSkill {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillInstallOutcome {
    pub installed: Vec<SkillMeta>,
    pub skipped: Vec<SkippedSkill>,
}

/// Installs every skill found under `staged` (recursively) into the central
/// store. One skill behaves exactly as before; a repo/zip/folder bundling
/// several skills installs all of them as separate skills. The user's
/// optional name only applies when exactly one skill is found. All skills
/// are validated before any is copied, so a bad bundle installs nothing.
/// Duplicate names inside one source never fail the whole install: the
/// first copy wins and later duplicates are reported as skipped.
fn install_staged_skills(
    home: &Path,
    staged: &Path,
    source: &str,
    name_override: Option<&str>,
) -> Result<SkillInstallOutcome, String> {
    let roots = find_skill_roots(staged)?;
    if roots.is_empty() {
        return Err(
            "no SKILL.md found in this source — a skill is a folder containing a              SKILL.md file (searched recursively). Point at the repo or folder              that contains the skill, e.g. a /tree/<branch>/<path> URL to the              skill folder."
                .into(),
        );
    }
    if roots.len() > MAX_SKILLS_PER_INSTALL {
        return Err(format!(
            "source contains {} skills; refusing to install more than {MAX_SKILLS_PER_INSTALL} at once",
            roots.len()
        ));
    }
    let single = roots.len() == 1;
    let mut planned: Vec<(PathBuf, SkillMeta, String)> = Vec::new();
    let mut skipped: Vec<SkippedSkill> = Vec::new();
    for root in &roots {
        let skill_md = std::fs::read_to_string(root.join("SKILL.md")).map_err(|e| e.to_string())?;
        let (fm_name, fm_desc) = parse_skill_frontmatter(&skill_md);
        let raw_name = (if single { name_override } else { None })
            .map(str::to_string)
            .or(fm_name)
            .or_else(|| {
                root.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .ok_or("could not determine skill name")?;
        let name = raw_name.trim().to_lowercase().replace(' ', "-");
        if !valid_slug(&name) {
            return Err(format!("invalid skill name {raw_name}"));
        }
        if let Some((_, _, first_md)) = planned.iter().find(|(_, m, _)| m.name == name) {
            let reason = if *first_md == skill_md {
                "duplicate name with identical SKILL.md; kept one copy".to_string()
            } else {
                "duplicate name with different content; kept the first copy".to_string()
            };
            skipped.push(SkippedSkill { name, reason });
            continue;
        }
        validate_skill_tree(root)?;
        planned.push((
            root.clone(),
            SkillMeta {
                name,
                description: fm_desc.unwrap_or_default(),
                source: source.to_string(),
                enabled: true,
                bundled: false,
                deleted: false,
            },
            skill_md,
        ));
    }
    let central = skills_central_dir(home);
    std::fs::create_dir_all(&central).map_err(|e| e.to_string())?;
    let mut all = read_skill_meta_file(&central);
    let mut installed = Vec::new();
    for (root, meta, _) in planned {
        let dest = central.join(&meta.name);
        if dest.exists() {
            std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
        }
        copy_dir(&root, &dest)?;
        all.insert(meta.name.clone(), meta.clone());
        installed.push(meta);
    }
    write_skill_meta_file(&central, &all)?;
    Ok(SkillInstallOutcome { installed, skipped })
}

pub fn set_skill_enabled(
    home: &Path,
    name: &str,
    enabled: bool,
) -> Result<Vec<SyncResult>, String> {
    if !valid_slug(name) {
        return Err("invalid skill name".into());
    }
    let central = skills_central_dir(home);
    if !central.join(name).join("SKILL.md").exists() {
        return Err(format!("skill {name} is not installed"));
    }
    let mut all = read_skill_meta_file(&central);
    let entry = all.entry(name.to_string()).or_insert_with(|| SkillMeta {
        name: name.to_string(),
        description: String::new(),
        source: String::new(),
        enabled,
        bundled: false,
        deleted: false,
    });
    entry.enabled = enabled;
    write_skill_meta_file(&central, &all)?;
    Ok(spread_skill(home, name, enabled))
}

pub fn delete_skill(home: &Path, name: &str) -> Result<Vec<SyncResult>, String> {
    if !valid_slug(name) {
        return Err("invalid skill name".into());
    }
    let results = spread_skill(home, name, false);
    let central = skills_central_dir(home);
    let dest = central.join(name);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
    }
    let mut all = read_skill_meta_file(&central);
    match all.get_mut(name) {
        // Deleted bundled skills stay deleted across updates/seeds until
        // the user restores them from Settings → Skills.
        Some(meta) if meta.bundled => {
            meta.deleted = true;
            meta.enabled = false;
        }
        _ => {
            all.remove(name);
        }
    }
    write_skill_meta_file(&central, &all)?;
    Ok(results)
}

/// Seeds the skills bundled with the app (ponytail + caveman, embedded at
/// build time from third_party/) into the central store. Runs on daemon
/// start. Rules:
/// - missing bundled skill → installed, enabled, spread;
/// - bundled skill from an older bundle version → contents refreshed,
///   the user's enabled/disabled choice is preserved;
/// - user disabled it → stays disabled; user deleted it → tombstone,
///   not re-seeded (see restore_bundled_skills);
/// - a same-named skill the user installed themselves → left untouched.
pub fn seed_bundled_skills(home: &Path) -> Vec<String> {
    // Group embedded files by skill name (first path component).
    let mut skills: std::collections::BTreeMap<String, (String, Vec<(&str, &[u8])>)> =
        std::collections::BTreeMap::new();
    for (source, rel, bytes) in BUNDLED_SKILL_FILES {
        let Some((name, _)) = rel.split_once('/') else {
            continue;
        };
        skills
            .entry(name.to_string())
            .or_insert_with(|| (source.to_string(), Vec::new()))
            .1
            .push((rel, bytes));
    }
    let central = skills_central_dir(home);
    if std::fs::create_dir_all(&central).is_err() {
        return Vec::new();
    }
    let mut all = read_skill_meta_file(&central);
    let mut seeded = Vec::new();
    for (name, (source, files)) in skills {
        if !valid_slug(&name) {
            continue;
        }
        let existing = all.get(&name).cloned();
        if let Some(meta) = &existing {
            if meta.deleted {
                continue;
            }
            if !meta.bundled {
                continue; // user's own skill with the same name
            }
            if meta.source == source && central.join(&name).join("SKILL.md").exists() {
                continue; // already seeded at this bundle version
            }
        }
        let dest = central.join(&name);
        if dest.exists() {
            let _ = std::fs::remove_dir_all(&dest);
        }
        let mut ok = true;
        for (rel, bytes) in &files {
            let target = central.join(rel);
            if let Some(parent) = target.parent() {
                if std::fs::create_dir_all(parent).is_err() {
                    ok = false;
                    break;
                }
            }
            if std::fs::write(&target, bytes).is_err() {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        let description = std::fs::read_to_string(dest.join("SKILL.md"))
            .ok()
            .and_then(|t| parse_skill_frontmatter(&t).1)
            .unwrap_or_default();
        let enabled = existing.as_ref().map(|m| m.enabled).unwrap_or(true);
        all.insert(
            name.clone(),
            SkillMeta {
                name: name.clone(),
                description,
                source,
                enabled,
                bundled: true,
                deleted: false,
            },
        );
        seeded.push(name);
    }
    if !seeded.is_empty() {
        let _ = write_skill_meta_file(&central, &all);
    }
    seeded
}

/// Clears deleted-bundled tombstones and re-seeds, for the Settings
/// "Restore bundled skills" button.
pub fn restore_bundled_skills(home: &Path) -> Vec<String> {
    let central = skills_central_dir(home);
    let mut all = read_skill_meta_file(&central);
    let mut changed = false;
    for meta in all.values_mut() {
        if meta.bundled && meta.deleted {
            meta.deleted = false;
            meta.enabled = true;
            changed = true;
        }
    }
    if changed {
        let _ = write_skill_meta_file(&central, &all);
    }
    seed_bundled_skills(home)
}

fn staging_dir(home: &Path) -> Result<PathBuf, String> {
    let dir = skills_central_dir(home).join(format!(".staging-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn install_skill_from_folder(
    home: &Path,
    folder: &Path,
    name_override: Option<&str>,
) -> Result<SkillInstallOutcome, String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    install_staged_skills(
        home,
        folder,
        &format!("folder:{}", folder.display()),
        name_override,
    )
}

/// Minimal ZIP reader (stored + deflate) with traversal/symlink refusal.
pub fn extract_zip(bytes: &[u8], dest: &Path) -> Result<(), String> {
    fn u16le(b: &[u8], off: usize) -> Result<usize, String> {
        b.get(off..off + 2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]) as usize)
            .ok_or_else(|| "truncated zip".to_string())
    }
    fn u32le(b: &[u8], off: usize) -> Result<u32, String> {
        b.get(off..off + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .ok_or_else(|| "truncated zip".to_string())
    }
    let mut off = 0usize;
    let mut total: u64 = 0;
    loop {
        if off >= bytes.len() {
            break;
        }
        let sig = u32le(bytes, off)?;
        if sig == 0x0201_4b50 || sig == 0x0605_4b50 {
            break; // central directory / end record
        }
        if sig != 0x0403_4b50 {
            return Err("not a zip file".into());
        }
        let method = u16le(bytes, off + 8)?;
        let comp_size = u32le(bytes, off + 18)? as usize;
        let name_len = u16le(bytes, off + 26)?;
        let extra_len = u16le(bytes, off + 28)?;
        let name_start = off + 30;
        let name = std::str::from_utf8(
            bytes
                .get(name_start..name_start + name_len)
                .ok_or("truncated zip")?,
        )
        .map_err(|_| "zip entry name is not UTF-8".to_string())?
        .to_string();
        let data_start = name_start + name_len + extra_len;
        let data = bytes
            .get(data_start..data_start + comp_size)
            .ok_or("truncated zip")?;
        off = data_start + comp_size;
        if name.ends_with('/') {
            continue;
        }
        // Path safety: no absolute, no traversal, no backslash tricks.
        let rel = Path::new(&name);
        if rel.is_absolute()
            || name.contains('\\')
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!("unsafe path in zip: {name}"));
        }
        let content: Vec<u8> = match method {
            0 => data.to_vec(),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(data)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("zip inflate failed: {e}"))?;
                out
            }
            other => return Err(format!("unsupported zip compression method {other}")),
        };
        total += content.len() as u64;
        if total > MAX_STAGED_BYTES {
            return Err("skill zip is too large (max 128 MB unpacked)".into());
        }
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&target, &content).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn install_skill_from_zip(
    home: &Path,
    bytes: &[u8],
    name_override: Option<&str>,
) -> Result<SkillInstallOutcome, String> {
    let staging = staging_dir(home)?;
    let result = extract_zip(bytes, &staging)
        .and_then(|_| install_staged_skills(home, &staging, "zip upload", name_override));
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Parses a GitHub skill source:
/// - https://github.com/<owner>/<repo>[/tree/<branch>/<path...>]
/// - https://raw.githubusercontent.com/<owner>/<repo>/<branch>/<path>/SKILL.md
/// Returns (tarball_url, subpath) or a raw SKILL.md URL.
pub fn parse_github_skill_url(url: &str) -> Result<GithubSkillSource, String> {
    let url = url.trim().trim_end_matches('/');
    if let Some(rest) = url.strip_prefix("https://raw.githubusercontent.com/") {
        if rest.ends_with("SKILL.md") {
            return Ok(GithubSkillSource::RawSkillMd(url.to_string()));
        }
        return Err("raw GitHub URL must point at a SKILL.md".into());
    }
    let rest = url
        .strip_prefix("https://github.com/")
        .ok_or_else(|| "only github.com skill URLs are supported".to_string())?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
        return Err("expected https://github.com/<owner>/<repo>".into());
    }
    let (owner, repo) = (parts[0], parts[1].trim_end_matches(".git"));
    let (branch, subpath) = if parts.len() >= 4 && parts[2] == "tree" {
        (parts[3].to_string(), parts[4..].join("/"))
    } else if parts.len() == 2 {
        ("HEAD".to_string(), String::new())
    } else {
        return Err("use the repo URL or a /tree/<branch>/<path> URL".into());
    };
    Ok(GithubSkillSource::Tarball {
        url: format!("https://codeload.github.com/{owner}/{repo}/tar.gz/{branch}"),
        subpath,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum GithubSkillSource {
    Tarball { url: String, subpath: String },
    RawSkillMd(String),
}

pub async fn install_skill_from_github(
    home: &Path,
    url: &str,
    name_override: Option<&str>,
) -> Result<SkillInstallOutcome, String> {
    let source = parse_github_skill_url(url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let staging = staging_dir(home)?;
    let result = async {
        match &source {
            GithubSkillSource::RawSkillMd(raw) => {
                let text = client
                    .get(raw)
                    .send()
                    .await
                    .map_err(|e| format!("could not download SKILL.md: {e}"))?
                    .error_for_status()
                    .map_err(|e| {
                        format!(
                            "download failed: {}",
                            e.status().map(|s| s.as_u16()).unwrap_or(0)
                        )
                    })?
                    .text()
                    .await
                    .map_err(|e| e.to_string())?;
                std::fs::write(staging.join("SKILL.md"), text).map_err(|e| e.to_string())?;
                install_staged_skills(home, &staging, url, name_override)
            }
            GithubSkillSource::Tarball {
                url: tar_url,
                subpath,
            } => {
                let bytes = client
                    .get(tar_url)
                    .send()
                    .await
                    .map_err(|e| format!("could not download the GitHub tarball: {e}"))?
                    .error_for_status()
                    .map_err(|e| {
                        format!(
                            "download failed: {}",
                            e.status().map(|s| s.as_u16()).unwrap_or(0)
                        )
                    })?
                    .bytes()
                    .await
                    .map_err(|e| e.to_string())?;
                if bytes.len() as u64 > MAX_SKILL_BYTES * 4 {
                    return Err("GitHub tarball is too large".into());
                }
                let gz = flate2::read::GzDecoder::new(&bytes[..]);
                let mut archive = tar::Archive::new(gz);
                let mut total: u64 = 0;
                for entry in archive.entries().map_err(|e| e.to_string())? {
                    let mut entry = entry.map_err(|e| e.to_string())?;
                    let path = entry.path().map_err(|e| e.to_string())?.into_owned();
                    // Strip the "<repo>-<branch>/" top folder, then keep only
                    // the requested subpath.
                    let mut comps = path.components();
                    let _top = comps.next();
                    let rel: PathBuf = comps.collect();
                    let rel = if subpath.is_empty() {
                        rel
                    } else {
                        match rel.strip_prefix(subpath) {
                            Ok(r) => r.to_path_buf(),
                            Err(_) => continue,
                        }
                    };
                    if rel.as_os_str().is_empty() {
                        continue;
                    }
                    if rel
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        return Err("unsafe path in tarball".into());
                    }
                    let kind = entry.header().entry_type();
                    if kind.is_symlink() || kind.is_hard_link() {
                        return Err("skill tarball contains a link; refused".into());
                    }
                    if kind.is_dir() {
                        continue;
                    }
                    total += entry.header().size().unwrap_or(0);
                    if total > MAX_STAGED_BYTES {
                        return Err("skill source is too large (max 128 MB unpacked)".into());
                    }
                    let target = staging.join(&rel);
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    let mut buf = Vec::new();
                    entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                    std::fs::write(&target, &buf).map_err(|e| e.to_string())?;
                }
                install_staged_skills(home, &staging, url, name_override)
            }
        }
    }
    .await;
    let _ = std::fs::remove_dir_all(&staging);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(id: &str) -> McpServer {
        McpServer {
            id: id.into(),
            name: id.into(),
            transport: "stdio".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "some-mcp".into()],
            env_names: vec!["MY_API_KEY".into()],
            url: String::new(),
            header_names: vec![],
            enabled: true,
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn old_stdio_presets_migrate_to_wrappers() {
        let mut servers = vec![
            McpServer {
                command: "uvx".into(),
                args: vec!["mcp-server-fetch".into()],
                ..server("fetch")
            },
            McpServer {
                command: "uvx".into(),
                args: vec![
                    "mcp-server-sqlite".into(),
                    "--db-path".into(),
                    "mine.db".into(),
                ],
                ..server("sqlite")
            },
            McpServer {
                command: "npx".into(),
                args: vec!["-y".into(), "@modelcontextprotocol/server-memory".into()],
                ..server("memory")
            },
            McpServer {
                command: "my-own".into(),
                args: vec![],
                ..server("fetch2")
            },
        ];
        assert!(migrate_preset_servers(&mut servers));
        assert_eq!(servers[0].command, "saisoe-mcp-fetch");
        assert!(servers[0].args.is_empty());
        assert_eq!(servers[1].command, "saisoe-mcp-sqlite");
        assert_eq!(servers[1].args, vec!["--db-path", "mine.db"]);
        assert_eq!(servers[2].command, "saisoe-mcp-memory");
        assert_eq!(servers[3].command, "my-own");
        assert!(!migrate_preset_servers(&mut servers));
        // Presets themselves point at the wrappers, never uvx/npx.
        for p in MCP_PRESETS.iter().filter(|p| p.transport == "stdio") {
            assert!(p.command.starts_with("saisoe-mcp-"), "{}", p.id);
        }
    }

    #[test]
    fn preset_wrappers_are_written() {
        let tmp = tempfile::tempdir().unwrap();
        write_mcp_preset_wrappers(tmp.path()).unwrap();
        for (_, wrapper) in PRESET_WRAPPERS {
            let path = tmp.path().join("bin").join(wrapper);
            assert!(path.is_file(), "{wrapper}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_ne!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o111,
                    0
                );
            }
        }
        for (_, wrapper) in PRESET_WRAPPERS {
            let body = read(&tmp.path().join("bin").join(wrapper));
            assert!(body.contains("OPENSSL_CONF"), "{wrapper}: {body}");
            assert!(body.contains("SSL_CERT_FILE"), "{wrapper}: {body}");
        }
        assert!(tmp.path().join("etc/tls/openssl.cnf").is_file());
        let memory = read(&tmp.path().join("bin/saisoe-mcp-memory"));
        assert!(memory.contains("install -g"), "{memory}");
        assert!(memory.contains("dist/index.js"), "{memory}");
        assert!(!memory.contains("npx"), "{memory}");
        let js = read(&tmp.path().join("lib/saisoe/mcp-presets.js"));
        assert!(js.contains("tools/list") && js.contains("list_tables"));
    }

    #[test]
    fn sync_merges_and_preserves_user_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"mine":{"command":"x"}},"other":1}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "model = \"gpt\"\n\n[mcp_servers.mine]\ncommand = \"x\"\n",
        )
        .unwrap();
        let servers = vec![server("demo")];
        let results = sync_mcp_configs(
            home,
            &servers,
            &[],
            Some(Path::new("/prefix/bin/saisoe-ctl")),
        );
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let engines: Vec<&str> = results.iter().map(|r| r.engine.as_str()).collect();
        assert_eq!(engines, vec!["claude", "codex", "opencode", "agy"]);
        // Removed engines get no config written anymore.
        for rel in [".config/kilo", ".qwen", ".openclaw", ".muse", ".hermes"] {
            assert!(!home.join(rel).exists(), "{rel} must not be created");
        }
        let claude: Value = serde_json::from_str(&read(&home.join(".claude.json"))).unwrap();
        assert_eq!(claude["mcpServers"]["mine"]["command"], "x");
        assert_eq!(
            claude["mcpServers"]["demo"]["env"]["MY_API_KEY"],
            "${MY_API_KEY}"
        );
        assert_eq!(claude["other"], 1);
        let codex = read(&home.join(".codex/config.toml"));
        assert!(codex.contains("[mcp_servers.mine]"), "{codex}");
        assert!(codex.contains("[mcp_servers.demo]"), "{codex}");
        assert!(codex.contains("env_vars = [\"MY_API_KEY\"]"), "{codex}");
        // No secret value anywhere: only env references.
        for rel in [
            ".claude.json",
            ".codex/config.toml",
            ".config/opencode/opencode.json",
            ".gemini/config/mcp_config.json",
        ] {
            let text = read(&home.join(rel));
            assert!(text.contains("demo"), "{rel}: {text}");
        }
        // Disable: managed entries removed, user entries kept.
        let mut disabled = servers.clone();
        disabled[0].enabled = false;
        let results = sync_mcp_configs(
            home,
            &disabled,
            &["demo".to_string()],
            Some(Path::new("/prefix/bin/saisoe-ctl")),
        );
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let claude: Value = serde_json::from_str(&read(&home.join(".claude.json"))).unwrap();
        assert!(claude["mcpServers"].get("demo").is_none());
        assert_eq!(claude["mcpServers"]["mine"]["command"], "x");
        let codex = read(&home.join(".codex/config.toml"));
        assert!(!codex.contains("mcp_servers.demo"), "{codex}");
        assert!(codex.contains("[mcp_servers.mine]"), "{codex}");
        // AGY: saisoe-ctl always present in mcp_config.json (the file
        // AGY actually reads), demo gone after disable, no env refs.
        let agy: Value =
            serde_json::from_str(&read(&home.join(".gemini/config/mcp_config.json"))).unwrap();
        assert_eq!(
            agy["mcpServers"]["saisoe"]["command"],
            "/prefix/bin/saisoe-ctl"
        );
        assert_eq!(agy["mcpServers"]["saisoe"]["args"][0], "mcp");
        // Eager declaration: AGY declares mcp_saisoe_<tool> up front.
        assert_eq!(
            agy["mcpServers"]["saisoe"]["tools"]["browser_open"]["eager"],
            true
        );
        assert_eq!(
            agy["mcpServers"]["saisoe"]["tools"]["browser_status"]["eager"],
            true
        );
        assert_eq!(
            agy["mcpServers"]["saisoe"]["tools"]
                .as_object()
                .unwrap()
                .len(),
            SAISOE_CTL_TOOLS.len()
        );
        assert!(agy["mcpServers"].get("demo").is_none());
        assert!(!home.join(".gemini/antigravity-cli/settings.json").exists());
    }

    #[test]
    fn agy_mcp_config_no_env_refs_and_stale_settings_cleaned() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // Stale managed entry in the old (wrong) location + a user entry.
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
        std::fs::write(
            home.join(".gemini/antigravity-cli/settings.json"),
            r#"{"model":"saisoe-9router","mcpServers":{"demo":{"command":"old"},"mine":{"command":"x"}}}"#,
        )
        .unwrap();
        let servers = vec![server("demo")];
        let results = sync_mcp_configs(
            home,
            &servers,
            &["demo".to_string()],
            Some(Path::new("/prefix/bin/saisoe-ctl")),
        );
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let agy: Value =
            serde_json::from_str(&read(&home.join(".gemini/config/mcp_config.json"))).unwrap();
        assert_eq!(
            agy["mcpServers"]["saisoe"]["command"],
            "/prefix/bin/saisoe-ctl"
        );
        // AGY does not expand ${VAR}: no env block may be written.
        assert!(agy["mcpServers"]["demo"].get("env").is_none(), "{agy}");
        let stale: Value =
            serde_json::from_str(&read(&home.join(".gemini/antigravity-cli/settings.json")))
                .unwrap();
        assert!(stale["mcpServers"].get("demo").is_none(), "{stale}");
        assert_eq!(stale["mcpServers"]["mine"]["command"], "x");
        assert_eq!(stale["model"], "saisoe-9router");
    }

    #[test]
    fn http_server_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mut s = server("remote");
        s.transport = "http".into();
        s.url = "https://example.com/mcp".into();
        s.header_names = vec!["Authorization".into()];
        s.env_names = vec![];
        let results = sync_mcp_configs(home, &[s], &[], None);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let claude: Value = serde_json::from_str(&read(&home.join(".claude.json"))).unwrap();
        assert_eq!(
            claude["mcpServers"]["remote"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(
            claude["mcpServers"]["remote"]["headers"]["Authorization"],
            "${Authorization}"
        );
        let codex = read(&home.join(".codex/config.toml"));
        assert!(codex.contains("env_http_headers"), "{codex}");
        let opencode: Value =
            serde_json::from_str(&read(&home.join(".config/opencode/opencode.json"))).unwrap();
        assert_eq!(opencode["mcp"]["remote"]["type"], "remote");
    }

    #[test]
    fn tools_list_parsing_json_and_sse() {
        let body = json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"a"},{"name":"b"}]}});
        assert_eq!(parse_tools_list(&body).unwrap(), vec!["a", "b"]);
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"x\"}]}}\n\n";
        let parsed = parse_mcp_http_body(sse).unwrap();
        assert_eq!(parse_tools_list(&parsed).unwrap(), vec!["x"]);
        let err = json!({"jsonrpc":"2.0","id":2,"error":{"message":"nope"}});
        assert_eq!(parse_tools_list(&err).unwrap_err(), "nope");
    }

    #[test]
    fn github_url_parsing() {
        assert_eq!(
            parse_github_skill_url("https://github.com/acme/skills").unwrap(),
            GithubSkillSource::Tarball {
                url: "https://codeload.github.com/acme/skills/tar.gz/HEAD".into(),
                subpath: String::new()
            }
        );
        assert_eq!(
            parse_github_skill_url("https://github.com/acme/skills/tree/main/pdf-tools").unwrap(),
            GithubSkillSource::Tarball {
                url: "https://codeload.github.com/acme/skills/tar.gz/main".into(),
                subpath: "pdf-tools".into()
            }
        );
        assert!(parse_github_skill_url("https://example.com/x").is_err());
    }

    #[test]
    fn skill_install_spread_disable_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let src = tmp.path().join("src-skill");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Does demo things\n---\nBody\n",
        )
        .unwrap();
        let metas = install_skill_from_folder(home, &src, None)
            .unwrap()
            .installed;
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "demo-skill");
        assert_eq!(metas[0].description, "Does demo things");
        let results = spread_skill(home, "demo-skill", true);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let engines: Vec<&str> = results.iter().map(|r| r.engine.as_str()).collect();
        assert_eq!(engines, vec!["claude", "codex", "opencode"]);
        for rel in [".qwen/skills", ".openclaw/skills", ".hermes/skills"] {
            assert!(!home.join(rel).exists(), "{rel} must not be created");
        }
        assert!(home.join(".claude/skills/demo-skill/SKILL.md").exists());
        assert!(home.join(".codex/skills/demo-skill/SKILL.md").exists());
        assert!(home
            .join(".config/opencode/skills/demo-skill/SKILL.md")
            .exists());
        let listed = list_skills(home);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].engines.iter().all(|e| e.ok));
        set_skill_enabled(home, "demo-skill", false).unwrap();
        assert!(!home.join(".claude/skills/demo-skill").exists());
        assert!(home.join(".saisoe/skills/demo-skill/SKILL.md").exists());
        delete_skill(home, "demo-skill").unwrap();
        assert!(list_skills(home).is_empty());
    }

    #[test]
    fn skill_zip_traversal_refused() {
        let tmp = tempfile::tempdir().unwrap();
        // Hand-build a stored zip with a traversal entry.
        fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            out
        }
        let evil = stored_zip("../evil/SKILL.md", b"x");
        assert!(extract_zip(&evil, tmp.path()).is_err());
        let good = stored_zip("demo/SKILL.md", b"---\nname: demo\n---\n");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let metas = install_skill_from_zip(&home, &good, None)
            .unwrap()
            .installed;
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "demo");
    }

    #[test]
    fn skill_multi_nested_folder_installs_all() {
        // Repo layout like dietrichgebert/ponytail: no SKILL.md at the root,
        // several skills nested under skills/<name>/.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        for name in ["ponytail", "ponytail-review", "ponytail-audit"] {
            let dir = repo.join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name} skill\n---\nBody\n"),
            )
            .unwrap();
        }
        std::fs::write(repo.join("README.md"), "hi").unwrap();
        // Name override must be ignored for a multi-skill source.
        let metas = install_skill_from_folder(&home, &repo, Some("ponytail"))
            .unwrap()
            .installed;
        let names: Vec<&str> = metas.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["ponytail", "ponytail-audit", "ponytail-review"]);
        for name in names {
            assert!(home
                .join(format!(".saisoe/skills/{name}/SKILL.md"))
                .exists());
            let results = spread_skill(&home, name, true);
            assert!(results.iter().all(|r| r.ok), "{results:?}");
            assert!(home
                .join(format!(".claude/skills/{name}/SKILL.md"))
                .exists());
        }
        assert_eq!(list_skills(&home).len(), 3);
    }

    #[test]
    fn skill_zip_github_wrapper_multi() {
        // GitHub "Download ZIP" layout: <repo>-main/skills/<name>/SKILL.md.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        fn stored_zip_multi(entries: &[(&str, &[u8])]) -> Vec<u8> {
            let mut out = Vec::new();
            for (name, data) in entries {
                out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
                out.extend_from_slice(&20u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(name.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(name.as_bytes());
                out.extend_from_slice(data);
            }
            out
        }
        let zip = stored_zip_multi(&[
            ("ponytail-main/README.md", b"hi"),
            (
                "ponytail-main/skills/ponytail/SKILL.md",
                b"---\nname: ponytail\n---\n",
            ),
            (
                "ponytail-main/skills/ponytail-help/SKILL.md",
                b"---\nname: ponytail-help\n---\n",
            ),
        ]);
        let metas = install_skill_from_zip(&home, &zip, Some("ponytail"))
            .unwrap()
            .installed;
        let names: Vec<&str> = metas.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["ponytail", "ponytail-help"]);
        assert!(home.join(".saisoe/skills/ponytail-help/SKILL.md").exists());
    }

    #[test]
    fn skill_no_skill_md_error_is_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let src = tmp.path().join("empty");
        std::fs::create_dir_all(src.join("docs")).unwrap();
        std::fs::write(src.join("docs/readme.md"), "no skill here").unwrap();
        let err = install_skill_from_folder(&home, &src, None).unwrap_err();
        assert!(err.contains("no SKILL.md found"), "{err}");
        assert!(err.contains("recursively"), "{err}");
    }

    #[test]
    fn frontmatter_block_scalars_and_quotes() {
        let folded = "---\nname: cavecrew\ndescription: >\n  Delegates to caveman subagents\n  for compressed work.\nlicense: MIT\n---\nBody\n";
        let (name, desc) = parse_skill_frontmatter(folded);
        assert_eq!(name.as_deref(), Some("cavecrew"));
        assert_eq!(
            desc.as_deref(),
            Some("Delegates to caveman subagents for compressed work.")
        );
        let folded_strip = "---\nname: x\ndescription: >-\n  one\n  two\n\n  three\n---\n";
        assert_eq!(
            parse_skill_frontmatter(folded_strip).1.as_deref(),
            Some("one two\nthree")
        );
        let literal = "---\nname: x\ndescription: |\n  line one\n  line two\n---\n";
        assert_eq!(
            parse_skill_frontmatter(literal).1.as_deref(),
            Some("line one\nline two")
        );
        let literal_strip = "---\nname: x\ndescription: |-2\n   indented\n   block\n---\n";
        assert_eq!(
            parse_skill_frontmatter(literal_strip).1.as_deref(),
            Some("indented\nblock")
        );
        let dq = "---\nname: x\ndescription: \"quoted: with colon\"\n---\n";
        assert_eq!(
            parse_skill_frontmatter(dq).1.as_deref(),
            Some("quoted: with colon")
        );
        let sq = "---\nname: x\ndescription: 'it''s fine'\n---\n";
        assert_eq!(parse_skill_frontmatter(sq).1.as_deref(), Some("it's fine"));
        let plain = "---\nname: x\ndescription: plain text\n  continued here\n---\n";
        assert_eq!(
            parse_skill_frontmatter(plain).1.as_deref(),
            Some("plain text continued here")
        );
    }

    #[test]
    fn skill_duplicate_names_skip_not_fail() {
        // Source like the one Kyra hit: banner-design twice (identical),
        // banner-design again elsewhere with different content, plus
        // other skills that must still install.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        let banner =
            "---\nname: banner-design\ndescription: >\n  Makes banners\n  nicely.\n---\nBody\n";
        for (rel, md) in [
            ("a/banner-design", banner),
            ("b/banner-design", banner),
            (
                "c/banner-design",
                "---\nname: banner-design\ndescription: Different one\n---\nOther\n",
            ),
            (
                "a/logo-design",
                "---\nname: logo-design\ndescription: Logos\n---\nBody\n",
            ),
        ] {
            let dir = repo.join(rel);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), md).unwrap();
        }
        let outcome = install_skill_from_folder(&home, &repo, None).unwrap();
        let names: Vec<&str> = outcome.installed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["banner-design", "logo-design"]);
        assert_eq!(outcome.skipped.len(), 2, "{:?}", outcome.skipped);
        assert!(outcome.skipped.iter().all(|k| k.name == "banner-design"));
        assert!(
            outcome.skipped[0].reason.contains("identical"),
            "{:?}",
            outcome.skipped
        );
        assert!(
            outcome.skipped[1].reason.contains("different"),
            "{:?}",
            outcome.skipped
        );
        // First copy won, folded description parsed.
        let listed = list_skills(&home);
        let b = listed.iter().find(|s| s.name == "banner-design").unwrap();
        assert_eq!(b.description, "Makes banners nicely.");
        assert_eq!(listed.len(), 2);
    }

    #[test]
    fn bundled_skills_seed_disable_delete_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let seeded = seed_bundled_skills(home);
        assert_eq!(seeded.len(), 29, "{seeded:?}");
        let listed = list_skills(home);
        assert_eq!(listed.len(), 29);
        assert!(listed.iter().all(|s| s.bundled && s.enabled));
        assert!(listed.iter().any(|s| s.name == "ponytail"));
        assert!(listed.iter().any(|s| s.name == "caveman"));
        // Re-seed at the same bundle version is a no-op.
        assert!(seed_bundled_skills(home).is_empty());
        // Disable survives re-seed.
        set_skill_enabled(home, "ponytail", false).unwrap();
        assert!(seed_bundled_skills(home).is_empty());
        let listed = list_skills(home);
        assert!(
            !listed
                .iter()
                .find(|s| s.name == "ponytail")
                .unwrap()
                .enabled
        );
        // Delete is a tombstone: not re-seeded silently.
        delete_skill(home, "caveman").unwrap();
        assert!(seed_bundled_skills(home).is_empty());
        assert_eq!(list_skills(home).len(), 28);
        // Restore brings it back.
        let restored = restore_bundled_skills(home);
        assert_eq!(restored, ["caveman"]);
        assert_eq!(list_skills(home).len(), 29);
        // A user-installed skill with a bundled name is left untouched.
        let src = tmp.path().join("mine");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: ponytail\ndescription: mine\n---\n",
        )
        .unwrap();
        install_skill_from_folder(home, &src, None).unwrap();
        assert!(seed_bundled_skills(home).is_empty());
        let listed = list_skills(home);
        let pony = listed.iter().find(|s| s.name == "ponytail").unwrap();
        assert!(!pony.bundled);
        assert_eq!(pony.description, "mine");
    }

    #[tokio::test]
    async fn stdio_test_against_fake_server() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("fake-mcp.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *initialize*) echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\"}}';;\n    *tools/list*) echo '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"echo\"},{\"name\":\"add\"}]}}';;\n  esac\ndone\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut s = server("fake");
        s.command = script.to_string_lossy().to_string();
        s.args = vec![];
        s.env_names = vec![];
        let result =
            test_mcp_server(&s, &HashMap::new(), &HashMap::new(), tmp.path(), tmp.path()).await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.tools, vec!["echo", "add"]);
    }

    #[test]
    fn browser_instruction_files_upsert_preserving_user_content() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/CLAUDE.md"), "# Mine\nkeep me\n").unwrap();
        let results = sync_browser_instruction_files(home);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        for rel in [
            ".claude/CLAUDE.md",
            ".codex/AGENTS.md",
            ".config/opencode/AGENTS.md",
            ".gemini/GEMINI.md",
        ] {
            let text = std::fs::read_to_string(home.join(rel)).unwrap();
            assert!(text.contains("BROWSER RULE"), "{rel}");
            assert!(text.contains("browser_open"), "{rel}");
        }
        let claude = std::fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap();
        assert!(claude.contains("keep me"));
        // Idempotent: second sync changes nothing, no duplicate block.
        sync_browser_instruction_files(home);
        let claude2 = std::fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap();
        assert_eq!(claude, claude2);
        assert_eq!(claude2.matches(BROWSER_BLOCK_START).count(), 1);
    }
}
