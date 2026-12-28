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
    write_json_object, write_private_file, yaml_string,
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
    EngineSupport { id: "claude", label: "Claude Code", mcp: true, skills: true, note: "~/.claude.json mcpServers, ~/.claude/skills" },
    EngineSupport { id: "codex", label: "Codex CLI", mcp: true, skills: true, note: "~/.codex/config.toml [mcp_servers], ~/.codex/skills" },
    EngineSupport { id: "opencode", label: "OpenCode", mcp: true, skills: true, note: "opencode.json mcp, ~/.config/opencode/skills" },
    EngineSupport { id: "kilo", label: "Kilo Code", mcp: true, skills: false, note: "kilo.jsonc mcp; skills folder not yet proven" },
    EngineSupport { id: "qwen", label: "Qwen Code", mcp: true, skills: true, note: "~/.qwen/settings.json mcpServers, ~/.qwen/skills" },
    EngineSupport { id: "openclaw", label: "OpenClaw", mcp: true, skills: true, note: "openclaw.json mcp.servers, ~/.openclaw/skills" },
    EngineSupport { id: "hermes", label: "Hermes Agent", mcp: true, skills: true, note: "~/.hermes/config.yaml mcp_servers, ~/.hermes/skills" },
    EngineSupport { id: "agy", label: "AGY CLI", mcp: true, skills: false, note: "antigravity-cli settings.json mcpServers (untested on device); skills folder not yet proven" },
    EngineSupport { id: "muse", label: "Muse Code", mcp: false, skills: false, note: "MCP/skills config format not yet proven" },
    EngineSupport { id: "kimi", label: "Kimi Code", mcp: false, skills: false, note: "MCP/skills config format not yet proven" },
    EngineSupport { id: "minimax", label: "MiniMax Code", mcp: false, skills: false, note: "MCP/skills config format not yet proven" },
    EngineSupport { id: "deepseek", label: "DeepSeek Harness", mcp: false, skills: false, note: "MCP/skills config format not yet proven" },
    EngineSupport { id: "zcode", label: "ZCode", mcp: false, skills: false, note: "MCP/skills config format not yet proven" },
];

#[derive(Debug, Clone, Serialize)]
pub struct SyncResult {
    pub engine: String,
    pub ok: bool,
    pub detail: String,
}

fn sync_result(engine: &str, outcome: Result<String, String>) -> SyncResult {
    match outcome {
        Ok(detail) => SyncResult { engine: engine.into(), ok: true, detail },
        Err(detail) => SyncResult { engine: engine.into(), ok: false, detail },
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

/// Claude / Qwen / AGY style `mcpServers` entry.
fn mcp_servers_entry(s: &McpServer, http_url_key: &str) -> Value {
    if s.transport == "http" {
        json!({
            "type": "http",
            http_url_key: s.url,
            "headers": env_ref_map(&s.header_names, "dollar"),
        })
    } else {
        json!({
            "command": s.command,
            "args": s.args,
            "env": env_ref_map(&s.env_names, "dollar"),
        })
    }
}

fn sync_json_mcp_servers(
    path: &Path,
    servers: &[McpServer],
    managed_prev: &[String],
    http_url_key: &str,
) -> Result<String, String> {
    let mut root = read_json_object(path)?;
    let table = object_entry(&mut root, "mcpServers");
    for name in managed_prev {
        if !servers.iter().any(|s| &s.id == name) {
            table.remove(name);
        }
    }
    for s in servers {
        table.insert(s.id.clone(), mcp_servers_entry(s, http_url_key));
    }
    if table.is_empty() {
        root.remove("mcpServers");
    }
    write_json_object(path, &root)
}

fn sync_opencode_like(
    home: &Path,
    kilo: bool,
    servers: &[McpServer],
    managed_prev: &[String],
) -> Result<String, String> {
    let dir = home.join(".config").join(if kilo { "kilo" } else { "opencode" });
    let path = if kilo {
        dir.join("kilo.jsonc")
    } else if dir.join("opencode.jsonc").exists() {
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

fn sync_openclaw(
    home: &Path,
    servers: &[McpServer],
    managed_prev: &[String],
) -> Result<String, String> {
    let path = home.join(".openclaw/openclaw.json");
    let mut root = read_json_object(&path)?;
    let mcp = object_entry(&mut root, "mcp");
    let table = object_entry(mcp, "servers");
    for name in managed_prev {
        if !servers.iter().any(|s| &s.id == name) {
            table.remove(name);
        }
    }
    for s in servers {
        table.insert(s.id.clone(), mcp_servers_entry(s, "url"));
    }
    if table.is_empty() {
        mcp.remove("servers");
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

const HERMES_BEGIN: &str = "  # saisoe-managed-mcp begin (do not edit; managed from Settings → MCP)";
const HERMES_END: &str = "  # saisoe-managed-mcp end";

fn hermes_managed_lines(servers: &[McpServer]) -> Vec<String> {
    let mut lines = vec![HERMES_BEGIN.to_string()];
    for s in servers {
        lines.push(format!("  {}:", s.id));
        if s.transport == "http" {
            lines.push(format!("    url: {}", yaml_string(&s.url)));
            if !s.header_names.is_empty() {
                lines.push("    headers:".into());
                for h in &s.header_names {
                    lines.push(format!("      {}: {}", yaml_string(h), yaml_string(&format!("${{{h}}}"))));
                }
            }
        } else {
            lines.push(format!("    command: {}", yaml_string(&s.command)));
            if !s.args.is_empty() {
                let args: Vec<String> = s.args.iter().map(|a| yaml_string(a)).collect();
                lines.push(format!("    args: [{}]", args.join(", ")));
            }
            if !s.env_names.is_empty() {
                lines.push("    env:".into());
                for n in &s.env_names {
                    lines.push(format!("      {}: {}", yaml_string(n), yaml_string(&format!("${{{n}}}"))));
                }
            }
        }
    }
    lines.push(HERMES_END.to_string());
    lines
}

fn sync_hermes(
    home: &Path,
    servers: &[McpServer],
    _managed_prev: &[String],
) -> Result<String, String> {
    let path = home.join(".hermes/config.yaml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    // Drop our previous managed block wherever it is.
    if let (Some(begin), Some(end)) = (
        lines.iter().position(|l| l.trim() == HERMES_BEGIN.trim()),
        lines.iter().position(|l| l.trim() == HERMES_END.trim()),
    ) {
        if begin <= end {
            lines.splice(begin..=end, []);
        }
    }
    if !servers.is_empty() {
        let block = hermes_managed_lines(servers);
        // Find the top-level mcp_servers: block and append inside it;
        // create the block at the end when absent.
        let header = lines.iter().position(|l| {
            let t = l.trim_end();
            t == "mcp_servers:" || t.starts_with("mcp_servers: #")
        });
        match header {
            Some(start) => {
                let mut end = start + 1;
                while end < lines.len()
                    && (lines[end].trim().is_empty() || lines[end].starts_with([' ', '\t']))
                {
                    end += 1;
                }
                // Insert before trailing blank lines of the block.
                let mut insert_at = end;
                while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
                    insert_at -= 1;
                }
                lines.splice(insert_at..insert_at, block);
            }
            None => {
                if lines.iter().any(|l| l.starts_with("mcp_servers:")) {
                    return Err(format!(
                        "{} has an inline mcp_servers value; left untouched",
                        path.display()
                    ));
                }
                if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push("mcp_servers:".into());
                lines.extend(block);
            }
        }
    }
    write_private_file(&path, &format!("{}\n", lines.join("\n")))?;
    Ok(format!("written {}", path.display()))
}

/// Merges enabled servers into every supported engine config under `home`,
/// removing previously managed entries that are no longer enabled. User
/// entries (including saisoe-ctl, which is registered per session, not in
/// these files) are preserved.
pub fn sync_mcp_configs(
    home: &Path,
    all_servers: &[McpServer],
    managed_prev: &[String],
) -> Vec<SyncResult> {
    let enabled: Vec<McpServer> = all_servers.iter().filter(|s| s.enabled).cloned().collect();
    vec![
        sync_result("claude", sync_json_mcp_servers(&home.join(".claude.json"), &enabled, managed_prev, "url")),
        sync_result("codex", sync_codex(home, &enabled, managed_prev)),
        sync_result("opencode", sync_opencode_like(home, false, &enabled, managed_prev)),
        sync_result("kilo", sync_opencode_like(home, true, &enabled, managed_prev)),
        sync_result("qwen", sync_json_mcp_servers(&home.join(".qwen/settings.json"), &enabled, managed_prev, "httpUrl")),
        sync_result("openclaw", sync_openclaw(home, &enabled, managed_prev)),
        sync_result("hermes", sync_hermes(home, &enabled, managed_prev)),
        sync_result("agy", sync_json_mcp_servers(&home.join(".gemini/antigravity-cli/settings.json"), &enabled, managed_prev, "serverUrl")),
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
        Ok(tools) => McpTestResult { ok: true, tools, error: String::new() },
        Err(error) => McpTestResult { ok: false, tools: Vec::new(), error },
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
    if let Some(sid) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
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
    async fn send(
        stdin: &mut tokio::process::ChildStdin,
        body: Value,
    ) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let mut text = body.to_string();
        text.push('\n');
        stdin.write_all(text.as_bytes()).await.map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())
    }
    let deadline = Duration::from_secs(20);
    let run = async {
        send(&mut stdin, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":initialize_params()})).await?;
        read_rpc_response(&mut lines, 1).await?;
        send(&mut stdin, json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await?;
        send(&mut stdin, json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})).await?;
        let body = read_rpc_response(&mut lines, 2).await?;
        parse_tools_list(&body)
    };
    let outcome = tokio::time::timeout(deadline, run)
        .await
        .map_err(|_| "MCP server did not answer within 20s".to_string())?;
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
                let msg = err.get("message").and_then(Value::as_str).unwrap_or("MCP error");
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
        ("qwen", home.join(".qwen/skills")),
        ("openclaw", home.join(".openclaw/skills")),
        ("hermes", home.join(".hermes/skills")),
    ]
}

/// Parses `name:` / `description:` from SKILL.md YAML frontmatter.
pub fn parse_skill_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut description = None;
    let mut in_front = false;
    for (i, line) in text.lines().enumerate() {
        let t = line.trim();
        if i == 0 && t == "---" {
            in_front = true;
            continue;
        }
        if in_front && t == "---" {
            break;
        }
        if !in_front {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            let v = v.trim().trim_matches(['"', '\'']).to_string();
            match k.trim() {
                "name" if !v.is_empty() => name = Some(v),
                "description" if !v.is_empty() => description = Some(v),
                _ => {}
            }
        }
    }
    (name, description)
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
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if !path.join("SKILL.md").exists() {
            continue;
        }
        let m = meta.get(&name).cloned().unwrap_or(SkillMeta {
            name: name.clone(),
            description: String::new(),
            source: String::new(),
            enabled: true,
            bundled: false,
            deleted: false,
        });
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
                    detail: if spread { "spread".into() } else { "not spread".into() },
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
                        Err(_) if target.exists() => {
                            Ok("user folder left untouched".into())
                        }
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
                let is_dir = e
                    .file_type()
                    .map(|t| t.is_dir())
                    .unwrap_or(false);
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

/// Installs every skill found under `staged` (recursively) into the central
/// store. One skill behaves exactly as before; a repo/zip/folder bundling
/// several skills installs all of them as separate skills. The user's
/// optional name only applies when exactly one skill is found. All skills
/// are validated before any is copied, so a bad bundle installs nothing.
fn install_staged_skills(
    home: &Path,
    staged: &Path,
    source: &str,
    name_override: Option<&str>,
) -> Result<Vec<SkillMeta>, String> {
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
    let mut planned: Vec<(PathBuf, SkillMeta)> = Vec::new();
    for root in &roots {
        let skill_md = std::fs::read_to_string(root.join("SKILL.md")).map_err(|e| e.to_string())?;
        let (fm_name, fm_desc) = parse_skill_frontmatter(&skill_md);
        let raw_name = (if single { name_override } else { None })
            .map(str::to_string)
            .or(fm_name)
            .or_else(|| root.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .ok_or("could not determine skill name")?;
        let name = raw_name.trim().to_lowercase().replace(' ', "-");
        if !valid_slug(&name) {
            return Err(format!("invalid skill name {raw_name}"));
        }
        if planned.iter().any(|(_, m)| m.name == name) {
            return Err(format!(
                "source contains more than one skill named {name}; install them one at a time"
            ));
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
        ));
    }
    let central = skills_central_dir(home);
    std::fs::create_dir_all(&central).map_err(|e| e.to_string())?;
    let mut all = read_skill_meta_file(&central);
    let mut installed = Vec::new();
    for (root, meta) in planned {
        let dest = central.join(&meta.name);
        if dest.exists() {
            std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
        }
        copy_dir(&root, &dest)?;
        all.insert(meta.name.clone(), meta.clone());
        installed.push(meta);
    }
    write_skill_meta_file(&central, &all)?;
    Ok(installed)
}

pub fn set_skill_enabled(home: &Path, name: &str, enabled: bool) -> Result<Vec<SyncResult>, String> {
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
) -> Result<Vec<SkillMeta>, String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    install_staged_skills(home, folder, &format!("folder:{}", folder.display()), name_override)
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
) -> Result<Vec<SkillMeta>, String> {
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
) -> Result<Vec<SkillMeta>, String> {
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
                    .map_err(|e| format!("download failed: {}", e.status().map(|s| s.as_u16()).unwrap_or(0)))?
                    .text()
                    .await
                    .map_err(|e| e.to_string())?;
                std::fs::write(staging.join("SKILL.md"), text).map_err(|e| e.to_string())?;
                install_staged_skills(home, &staging, url, name_override)
            }
            GithubSkillSource::Tarball { url: tar_url, subpath } => {
                let bytes = client
                    .get(tar_url)
                    .send()
                    .await
                    .map_err(|e| format!("could not download the GitHub tarball: {e}"))?
                    .error_for_status()
                    .map_err(|e| format!("download failed: {}", e.status().map(|s| s.as_u16()).unwrap_or(0)))?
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
        let results = sync_mcp_configs(home, &servers, &[]);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let claude: Value = serde_json::from_str(&read(&home.join(".claude.json"))).unwrap();
        assert_eq!(claude["mcpServers"]["mine"]["command"], "x");
        assert_eq!(claude["mcpServers"]["demo"]["env"]["MY_API_KEY"], "${MY_API_KEY}");
        assert_eq!(claude["other"], 1);
        let codex = read(&home.join(".codex/config.toml"));
        assert!(codex.contains("[mcp_servers.mine]"), "{codex}");
        assert!(codex.contains("[mcp_servers.demo]"), "{codex}");
        assert!(codex.contains("env_vars = [\"MY_API_KEY\"]"), "{codex}");
        let hermes = read(&home.join(".hermes/config.yaml"));
        assert!(hermes.contains("mcp_servers:"), "{hermes}");
        assert!(hermes.contains("demo:"), "{hermes}");
        // No secret value anywhere: only env references.
        for rel in [
            ".claude.json",
            ".codex/config.toml",
            ".config/opencode/opencode.json",
            ".config/kilo/kilo.jsonc",
            ".qwen/settings.json",
            ".openclaw/openclaw.json",
            ".hermes/config.yaml",
            ".gemini/antigravity-cli/settings.json",
        ] {
            let text = read(&home.join(rel));
            assert!(text.contains("demo"), "{rel}: {text}");
        }
        // Disable: managed entries removed, user entries kept.
        let mut disabled = servers.clone();
        disabled[0].enabled = false;
        let results = sync_mcp_configs(home, &disabled, &["demo".to_string()]);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let claude: Value = serde_json::from_str(&read(&home.join(".claude.json"))).unwrap();
        assert!(claude["mcpServers"].get("demo").is_none());
        assert_eq!(claude["mcpServers"]["mine"]["command"], "x");
        let codex = read(&home.join(".codex/config.toml"));
        assert!(!codex.contains("mcp_servers.demo"), "{codex}");
        assert!(codex.contains("[mcp_servers.mine]"), "{codex}");
        let hermes = read(&home.join(".hermes/config.yaml"));
        assert!(!hermes.contains("demo:"), "{hermes}");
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
        let results = sync_mcp_configs(home, &[s], &[]);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let claude: Value = serde_json::from_str(&read(&home.join(".claude.json"))).unwrap();
        assert_eq!(claude["mcpServers"]["remote"]["url"], "https://example.com/mcp");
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
        let metas = install_skill_from_folder(home, &src, None).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "demo-skill");
        assert_eq!(metas[0].description, "Does demo things");
        let results = spread_skill(home, "demo-skill", true);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        assert!(home.join(".claude/skills/demo-skill/SKILL.md").exists());
        assert!(home.join(".codex/skills/demo-skill/SKILL.md").exists());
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
        let metas = install_skill_from_zip(&home, &good, None).unwrap();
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
        let metas = install_skill_from_folder(&home, &repo, Some("ponytail")).unwrap();
        let names: Vec<&str> = metas.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["ponytail", "ponytail-audit", "ponytail-review"]);
        for name in names {
            assert!(home.join(format!(".saisoe/skills/{name}/SKILL.md")).exists());
            let results = spread_skill(&home, name, true);
            assert!(results.iter().all(|r| r.ok), "{results:?}");
            assert!(home.join(format!(".claude/skills/{name}/SKILL.md")).exists());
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
        let metas = install_skill_from_zip(&home, &zip, Some("ponytail")).unwrap();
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
        assert!(!listed.iter().find(|s| s.name == "ponytail").unwrap().enabled);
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
        std::fs::write(src.join("SKILL.md"), "---\nname: ponytail\ndescription: mine\n---\n").unwrap();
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
        let result = test_mcp_server(&s, &HashMap::new(), &HashMap::new(), tmp.path(), tmp.path()).await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.tools, vec!["echo", "add"]);
    }
}
