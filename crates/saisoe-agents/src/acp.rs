use crate::{AgentStreamEvent, AgentTurnRequest, EventSender, ToolExecutor};
use anyhow::{anyhow, Result};
use saisoe_core::SessionStatus;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{watch, Mutex};

const DEFAULT_MAX_ACP_CONNS: usize = 3;
const DEFAULT_ACP_IDLE_TTL: Duration = Duration::from_secs(600);

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(unix)]
async fn terminate_acp_child(child: &mut Child) {
    if let Some(pid) = child.id() {
        if pid > 0 {
            let pgid = -(pid as libc::pid_t);
            unsafe {
                let _ = libc::kill(pgid, libc::SIGTERM);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            unsafe {
                let _ = libc::kill(pgid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill().await;
}

#[cfg(not(unix))]
async fn terminate_acp_child(child: &mut Child) {
    let _ = child.kill().await;
}

/// Turns one raw ACP stderr line into at most one short chat notice.
/// Engine logs (OpenCode PRINT_LOGS, AGY google.Init, MCP stack dumps)
/// stay in the daemon log; chat only sees actionable summaries, one
/// per failed MCP server. Returns None for routine log noise.
fn classify_acp_stderr(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("mcp connect failed")
        || lower.contains("mcp transport error")
        || lower.contains("mcp server process exited")
    {
        let name = line
            .split("server=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap_or("unknown")
            .trim_matches('"');
        return Some(format!(
            "MCP server '{name}' failed to start; continuing without it. Check Settings -> MCP."
        ));
    }
    if lower.contains("google.init") || lower.contains("initialized android local timezone") {
        return None;
    }
    // OpenCode watcher EACCES on Android ancestors (/ , /storage):
    // noise, not actionable; watcher is disabled at spawn, this
    // covers older binaries. Raw line stays in the daemon log.
    if lower.contains("failed to watch directory") {
        return None;
    }
    if lower.contains("level=error")
        || lower.contains("level=fatal")
        || lower.starts_with("error")
        || lower.contains("standalone server exited")
        || lower.contains("permission denied")
    {
        let mut text: String = line.chars().take(220).collect();
        if line.chars().count() > 220 {
            text.push_str("...");
        }
        return Some(text);
    }
    None
}

fn default_acp_command_for_provider(provider: &str) -> &'static str {
    match provider.to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => "agy acp",
        _ => "opencode acp",
    }
}

fn is_known_auth_hint_provider(provider: &str) -> bool {
    matches!(
        provider.to_ascii_lowercase().as_str(),
        "agy" | "antigravity"
    )
}

fn format_acp_auth_hint(provider: &str, message: &str) -> String {
    match provider.to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => format!(
            "AGY CLI authentication required (-32000): {message}. Open Terminal and run 'agy login' (or configure GEMINI_API_KEY in Settings -> Engines)."
        ),
        _ => format!("ACP authentication required (-32000): {message}."),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcpOptionChoice {
    pub value: String,
    pub name: String,
    pub description: String,
    pub group: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcpConfigOption {
    pub id: String,
    pub name: String,
    pub category: String,
    pub current_value: String,
    pub options: Vec<AcpOptionChoice>,
    /// `"config_option"` | `"legacy_model"` | `"legacy_mode"`
    pub transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcpSessionInfo {
    pub acp_session_id: String,
    pub agent_name: String,
    pub config_options: Vec<AcpConfigOption>,
}

struct AcpConnection {
    child: Child,
    stdin: ChildStdin,
    lines: tokio::io::Lines<BufReader<ChildStdout>>,
    next_id: u64,
    command_key: String,
    info: AcpSessionInfo,
    prompt_count: u64,
    stderr_sink: Arc<StdMutex<Option<EventSender>>>,
    tool_titles: HashMap<String, String>,
}

impl AcpConnection {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

#[derive(Clone)]
struct AcpPoolEntry {
    conn: Arc<Mutex<AcpConnection>>,
    in_flight: Arc<AtomicBool>,
    last_used_ms: Arc<AtomicU64>,
}

impl AcpPoolEntry {
    fn new(conn: Arc<Mutex<AcpConnection>>) -> Self {
        Self {
            conn,
            in_flight: Arc::new(AtomicBool::new(false)),
            last_used_ms: Arc::new(AtomicU64::new(now_millis())),
        }
    }

    fn acquire_guard(&self) -> InFlightGuard {
        self.in_flight.store(true, Ordering::SeqCst);
        self.last_used_ms.store(now_millis(), Ordering::SeqCst);
        InFlightGuard {
            in_flight: self.in_flight.clone(),
            last_used_ms: self.last_used_ms.clone(),
        }
    }
}

struct InFlightGuard {
    in_flight: Arc<AtomicBool>,
    last_used_ms: Arc<AtomicU64>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.last_used_ms.store(now_millis(), Ordering::SeqCst);
        self.in_flight.store(false, Ordering::SeqCst);
    }
}

/// Manages persistent ACP v1 stdio child processes keyed by Saisoe session ID.
/// Holds the map mutex only for lookup/insert so parallel workers never block each other.
/// Enforces an LRU idle pool cap and idle TTL reaper to prevent Android LMK pressure.
#[derive(Clone)]
pub struct AcpManager {
    conns: Arc<Mutex<HashMap<String, AcpPoolEntry>>>,
    max_conns: usize,
    idle_ttl: Duration,
}

impl Default for AcpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AcpManager {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_ACP_CONNS, DEFAULT_ACP_IDLE_TTL)
    }

    pub fn with_limits(max_conns: usize, idle_ttl: Duration) -> Self {
        Self {
            conns: Arc::new(Mutex::new(HashMap::new())),
            max_conns: max_conns.max(1),
            idle_ttl,
        }
    }

    pub async fn pool_len(&self) -> usize {
        self.conns.lock().await.len()
    }

    pub async fn has_session(&self, session_id: &str) -> bool {
        self.conns.lock().await.contains_key(session_id)
    }

    pub async fn reap_idle(&self) -> usize {
        let now = now_millis();
        let ttl_ms = self.idle_ttl.as_millis() as u64;
        let evicted: Vec<AcpPoolEntry> = {
            let mut map = self.conns.lock().await;
            let stale_keys: Vec<String> = map
                .iter()
                .filter(|(_, entry)| {
                    !entry.in_flight.load(Ordering::SeqCst)
                        && now.saturating_sub(entry.last_used_ms.load(Ordering::SeqCst)) >= ttl_ms
                })
                .map(|(k, _)| k.clone())
                .collect();
            stale_keys
                .into_iter()
                .filter_map(|k| map.remove(&k))
                .collect()
        };
        let count = evicted.len();
        for entry in evicted {
            let mut conn = entry.conn.lock().await;
            terminate_acp_child(&mut conn.child).await;
        }
        count
    }

    pub async fn close_all(&self) {
        let all: Vec<AcpPoolEntry> = {
            let mut map = self.conns.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for entry in all {
            let mut conn = entry.conn.lock().await;
            terminate_acp_child(&mut conn.child).await;
        }
    }

    pub async fn ensure_connected(
        &self,
        req: &AgentTurnRequest,
        executor: Arc<dyn ToolExecutor>,
        cancel: watch::Receiver<bool>,
    ) -> Result<AcpSessionInfo> {
        let entry = self.get_or_spawn_conn(req, None, executor, cancel).await?;
        let _guard = entry.acquire_guard();
        let conn = entry.conn.lock().await;
        Ok(conn.info.clone())
    }

    pub async fn set_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionInfo> {
        let entry = {
            let map = self.conns.lock().await;
            map.get(session_id)
                .cloned()
                .ok_or_else(|| anyhow!("ACP session `{session_id}` is not connected"))?
        };
        let _guard = entry.acquire_guard();
        let mut conn = entry.conn.lock().await;
        let (_tx, mut dummy_cancel) = watch::channel(false);
        let noop_exec: Arc<dyn ToolExecutor> = Arc::new(NoopExecutor);
        apply_option_on_conn(
            &mut conn,
            session_id,
            config_id,
            value,
            None,
            &noop_exec,
            &mut dummy_cancel,
        )
        .await?;
        Ok(conn.info.clone())
    }

    pub async fn run_prompt(
        &self,
        req: &AgentTurnRequest,
        events: EventSender,
        executor: Arc<dyn ToolExecutor>,
        cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        // OpenCode 2.x spawns a private standalone server per ACP
        // process; on a fresh/upgraded database concurrent starts race
        // its migrations and the loser exits before readiness (upstream
        // anomalyco/opencode#53879). That failure happens before any
        // prompt executes, so one fresh-process retry is safe.
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .run_prompt_once(req, events.clone(), executor.clone(), cancel.clone())
                .await
            {
                Err(e)
                    if attempt == 1
                        && e.to_string()
                            .contains("Standalone server exited before reporting readiness") =>
                {
                    let _ = events.send(AgentStreamEvent::Notice {
                        level: "info".into(),
                        text: "OpenCode server lost its startup race; retrying once.".into(),
                    });
                    self.close_session(&req.session_id).await;
                    tokio::time::sleep(Duration::from_millis(750)).await;
                }
                other => return other,
            }
        }
    }

    async fn run_prompt_once(
        &self,
        req: &AgentTurnRequest,
        events: EventSender,
        executor: Arc<dyn ToolExecutor>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        let _ = events.send(AgentStreamEvent::Status(SessionStatus::Working));

        let entry = self
            .get_or_spawn_conn(req, Some(events.clone()), executor.clone(), cancel.clone())
            .await?;
        let _guard = entry.acquire_guard();

        let mut fatal_drop = false;
        let result = {
            let mut conn = entry.conn.lock().await;
            if let Ok(mut sink) = conn.stderr_sink.lock() {
                *sink = Some(events.clone());
            }

            if conn.info.acp_session_id != "default" && !conn.info.acp_session_id.trim().is_empty()
            {
                let current_model = conn
                    .info
                    .config_options
                    .iter()
                    .find(|o| o.id == "model" || o.category == "model")
                    .map(|o| o.current_value.clone())
                    .filter(|m| !m.trim().is_empty());
                let _ = events.send(AgentStreamEvent::SessionMeta {
                    external_session_id: Some(conn.info.acp_session_id.clone()),
                    model: current_model,
                });
            }

            let mut prompt_text = String::new();
            if conn.prompt_count == 0 && !req.system_preamble.trim().is_empty() {
                prompt_text.push_str(req.system_preamble.trim());
                prompt_text.push_str("\n\n---\n\n");
            }
            prompt_text.push_str(&req.prompt);

            let req_id = conn.alloc_id();
            let acp_sid = conn.info.acp_session_id.clone();
            let prompt_req = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "session/prompt",
                "params": {
                    "sessionId": acp_sid,
                    "prompt": [
                        { "type": "text", "text": prompt_text }
                    ]
                }
            });

            let send_res = send_json_line(&mut conn.stdin, &prompt_req).await;
            let turn_res = match send_res {
                Ok(()) => {
                    read_until_id_on_conn(
                        &mut conn,
                        req_id,
                        &req.session_id,
                        Some(&events),
                        &executor,
                        &mut cancel,
                    )
                    .await
                }
                Err(e) => {
                    fatal_drop = true;
                    Err(RpcError::IoOrExit(format!(
                        "failed sending ACP prompt: {e}"
                    )))
                }
            };

            if let Ok(mut sink) = conn.stderr_sink.lock() {
                *sink = None;
            }

            match turn_res {
                Ok(_) => {
                    conn.prompt_count += 1;
                    Ok(())
                }
                Err(RpcError::Cancelled) => {
                    let _ = send_json_line(
                        &mut conn.stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/cancel",
                            "params": { "sessionId": acp_sid }
                        }),
                    )
                    .await;
                    Err(anyhow!("turn cancelled by user"))
                }
                Err(RpcError::IoOrExit(msg)) => {
                    fatal_drop = true;
                    Err(anyhow!(msg))
                }
                Err(RpcError::JsonRpc {
                    code: -32000,
                    message,
                }) if is_known_auth_hint_provider(&req.provider)
                    || req
                        .command
                        .as_deref()
                        .and_then(|c| split_command(c).into_iter().next())
                        .and_then(|bin| {
                            Path::new(&bin)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .map(|n| {
                                    n.eq_ignore_ascii_case("agy")
                                        || n.eq_ignore_ascii_case("antigravity")
                                })
                        })
                        .unwrap_or(false) =>
                {
                    Err(anyhow!("{}", format_acp_auth_hint(&req.provider, &message)))
                }
                Err(RpcError::JsonRpc { message, .. }) => Err(anyhow!("ACP error: {message}")),
            }
        };

        if fatal_drop {
            self.close_session(&req.session_id).await;
        }

        if result.is_ok() {
            let _ = events.send(AgentStreamEvent::Status(SessionStatus::Done));
            let _ = events.send(AgentStreamEvent::Finished);
        }
        result
    }

    pub async fn close_session(&self, session_id: &str) {
        let removed = {
            let mut map = self.conns.lock().await;
            map.remove(session_id)
        };
        if let Some(entry) = removed {
            let mut conn = entry.conn.lock().await;
            terminate_acp_child(&mut conn.child).await;
        }
    }

    async fn get_or_spawn_conn(
        &self,
        req: &AgentTurnRequest,
        events: Option<EventSender>,
        executor: Arc<dyn ToolExecutor>,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<AcpPoolEntry> {
        let default_cmd = if req.command.as_deref().unwrap_or("").trim().is_empty() {
            default_acp_command_for_provider(&req.provider).to_string()
        } else {
            req.command.clone().unwrap_or_default()
        };
        let command_key = format!("{}|{}", default_cmd, req.worktree_path.display());

        let existing = {
            let map = self.conns.lock().await;
            map.get(&req.session_id).cloned()
        };

        if let Some(entry) = existing {
            entry.last_used_ms.store(now_millis(), Ordering::SeqCst);
            let reusable = {
                let mut conn = entry.conn.lock().await;
                conn.command_key == command_key && conn.child.try_wait().ok().flatten().is_none()
            };
            if reusable {
                return Ok(entry);
            }
            self.close_session(&req.session_id).await;
        }

        let parts = split_command(&default_cmd);
        if parts.is_empty() {
            return Err(anyhow!("ACP command is empty"));
        }
        let bin = &parts[0];
        let args = &parts[1..];
        let resolved = resolve_executable(bin, req.prefix_dir.as_deref(), &req.extra_env);

        let mut cmd = Command::new(&resolved);
        cmd.args(args)
            .current_dir(&req.worktree_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);

        // Secrets first, then the daemon-built environment: derived values
        // (e.g. the 9router preset's GEMINI_API_KEY for AGY) must win over
        // the plain saved provider keys.
        for (k, v) in &req.secrets {
            if !v.is_empty() {
                cmd.env(k, v);
            }
        }
        for (k, v) in &req.extra_env {
            // Empty value = explicitly remove (e.g. built-in AGY
            // clearing GOOGLE_GEMINI_BASE_URL/GEMINI_API_KEY so its
            // own login wins over preset/saved/inherited values).
            if v.is_empty() {
                cmd.env_remove(k);
            } else {
                cmd.env(k, v);
            }
        }
        cmd.env("SAISOE_DAEMON_URL", &req.daemon_url)
            .env("SAISOE_SESSION_ID", &req.session_id)
            .env("SAISOE_TOKEN", &req.daemon_token);
        // Diagnostics label only (tahap 5): if the engine passes its
        // environment to saisoe-ctl, the startup report can name the
        // engine; if it strips the environment, both this label and
        // SAISOE_TOKEN go missing together, which is itself the
        // signal. The daemon allowlists the value.
        cmd.env(
            "SAISOE_ENGINE",
            if is_known_auth_hint_provider(&req.provider) {
                "agy"
            } else {
                "opencode"
            },
        );
        // OpenCode 2.x takes its directory from PWD when set and its
        // standalone server writes state/db/logs under XDG dirs; a stale
        // inherited PWD or missing dirs make that server exit before
        // readiness. Pin PWD to the worktree, create the dirs, and let
        // the server's own logs reach stderr (summarised for chat, raw in daemon log)
        // instead of being swallowed.
        cmd.env("PWD", &req.worktree_path);
        for key in [
            "TMPDIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
        ] {
            if let Some((_, dir)) = req.extra_env.iter().find(|(k, _)| k == key) {
                if !dir.is_empty() {
                    let _ = std::fs::create_dir_all(dir);
                }
            }
        }
        let bin_name = Path::new(bin)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(bin);
        if bin_name.eq_ignore_ascii_case("opencode") {
            cmd.env("OPENCODE_PRINT_LOGS", "1");
            cmd.env("OPENCODE_DISABLE_AUTOUPDATE", "1");
            // Upstream flag (anomalyco/opencode flag.ts): the file
            // watcher walks ancestors of the worktree and on Android
            // spams EACCES for / and /storage (v1.4.23 phone report).
            // ACP chat does not consume watcher events.
            cmd.env("OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER", "true");
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Err(anyhow!("{}", diagnose_spawn_error(bin, &resolved, &e)));
            }
        };

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to open ACP stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to open ACP stdout"))?;
        let stderr = child.stderr.take();
        let stderr_sink: Arc<StdMutex<Option<EventSender>>> =
            Arc::new(StdMutex::new(events.clone()));

        if let Some(se) = stderr {
            let sink_ref = stderr_sink.clone();
            tokio::spawn(async move {
                let mut r = BufReader::new(se).lines();
                let mut shown: std::collections::HashSet<String> = std::collections::HashSet::new();
                while let Ok(Some(line)) = r.next_line().await {
                    if !line.trim().is_empty() {
                        tracing::debug!("acp stderr: {line}");
                        // Chat gets short summaries only, deduped; the
                        // raw engine log stays in the daemon log.
                        if let Some(text) = classify_acp_stderr(&line) {
                            if shown.len() < 8 && shown.insert(text.clone()) {
                                if let Ok(guard) = sink_ref.lock() {
                                    if let Some(ev) = guard.as_ref() {
                                        let _ = ev.send(AgentStreamEvent::Notice {
                                            level: "info".into(),
                                            text,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }

        let mut conn = AcpConnection {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
            command_key,
            info: AcpSessionInfo {
                acp_session_id: "default".into(),
                agent_name: bin.to_string(),
                config_options: Vec::new(),
            },
            prompt_count: 0,
            stderr_sink,
            tool_titles: HashMap::new(),
        };

        // 1. initialize handshake
        let init_id = conn.alloc_id();
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": {
                    "name": "saisoe-code",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "clientCapabilities": {
                    "fs": { "readTextFile": true, "writeTextFile": true },
                    "terminal": true
                }
            }
        });
        send_json_line(&mut conn.stdin, &init_req).await?;
        let init_resp = read_until_id_on_conn(
            &mut conn,
            init_id,
            &req.session_id,
            events.as_ref(),
            &executor,
            &mut cancel,
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;

        if let Some(name) = init_resp
            .pointer("/result/agentInfo/name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            conn.info.agent_name = name.to_string();
        }

        // 2. session/resume (if saved ID exists) or session/new.
        // AGY must see saisoe-ctl through ONE path only:
        // ~/.gemini/config/mcp_config.json with eager tools, giving the
        // documented names mcp_saisoe_<tool>. Registering it here too
        // (ACP mcpServers) made AGY namespace the tools with an
        // undocumented hash (saisoe_86a5a797_browser_status, v1.4.28/29
        // phone reports) that combo models then mangled. OpenCode has
        // no such config-file path for saisoe-ctl, so it keeps the ACP
        // registration.
        let is_agy_engine = is_known_auth_hint_provider(&req.provider);
        let mut mcp_servers = Vec::new();
        if !is_agy_engine {
            if let Some(ctl) = &req.saisoe_ctl_path {
                mcp_servers.push(json!({
                    "name": "saisoe",
                    "command": ctl.to_string_lossy(),
                    "args": ["mcp"],
                    "env": [
                        { "name": "SAISOE_DAEMON_URL", "value": req.daemon_url },
                        { "name": "SAISOE_SESSION_ID", "value": req.session_id },
                        { "name": "SAISOE_TOKEN", "value": req.daemon_token }
                    ]
                }));
            }
        }

        let mut resumed_result: Option<(String, Value)> = None;
        if let Some(saved_sid) = req
            .resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
        {
            let resume_id = conn.alloc_id();
            let resume_req = json!({
                "jsonrpc": "2.0",
                "id": resume_id,
                "method": "session/resume",
                "params": {
                    "sessionId": saved_sid,
                    "cwd": req.worktree_path.to_string_lossy(),
                    "mcpServers": mcp_servers
                }
            });
            if send_json_line(&mut conn.stdin, &resume_req).await.is_ok() {
                if let Ok(resume_resp) = read_until_id_on_conn(
                    &mut conn,
                    resume_id,
                    &req.session_id,
                    events.as_ref(),
                    &executor,
                    &mut cancel,
                )
                .await
                {
                    let val = resume_resp.get("result").cloned().unwrap_or(json!({}));
                    // OpenCode ACP may omit sessionId on resume/load (issue #42442); preserve saved_sid.
                    let sid = val
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(saved_sid)
                        .to_string();
                    resumed_result = Some((sid, val));
                }
            }
        }

        let (acp_sid, result_val) = if let Some((sid, val)) = resumed_result {
            (sid, val)
        } else {
            let new_id = conn.alloc_id();
            let new_session_req = json!({
                "jsonrpc": "2.0",
                "id": new_id,
                "method": "session/new",
                "params": {
                    "cwd": req.worktree_path.to_string_lossy(),
                    "mcpServers": mcp_servers
                }
            });
            send_json_line(&mut conn.stdin, &new_session_req).await?;
            let is_agy = req.provider.eq_ignore_ascii_case("agy")
                || split_command(&conn.command_key.split('|').next().unwrap_or(""))
                    .first()
                    .and_then(|bin| Path::new(bin).file_name().and_then(|n| n.to_str()))
                    .map(|n| n.eq_ignore_ascii_case("agy") || n.eq_ignore_ascii_case("antigravity"))
                    .unwrap_or(false);
            let session_resp = read_until_id_on_conn(
                &mut conn,
                new_id,
                &req.session_id,
                events.as_ref(),
                &executor,
                &mut cancel,
            )
            .await
            .map_err(|e| match e {
                RpcError::JsonRpc {
                    code: -32000,
                    message,
                } if is_agy || is_known_auth_hint_provider(&req.provider) => {
                    anyhow!("{}", format_acp_auth_hint(&req.provider, &message))
                }
                other => anyhow!("{other}"),
            })?;

            let val = session_resp.get("result").cloned().unwrap_or(json!({}));
            let sid = val
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();
            (sid, val)
        };

        conn.info.acp_session_id = acp_sid;
        conn.info.config_options = parse_session_options(&result_val);

        // Apply persisted session model best-effort if advertised and different from current.
        if !req.model.trim().is_empty() && req.model.trim() != "default" {
            if let Some(model_opt) = conn
                .info
                .config_options
                .iter()
                .find(|o| o.id == "model" || o.category == "model")
            {
                if model_opt.current_value != req.model.trim() {
                    let target_id = model_opt.id.clone();
                    let target_val = req.model.trim().to_string();
                    let _ = apply_option_on_conn(
                        &mut conn,
                        &req.session_id,
                        &target_id,
                        &target_val,
                        events.as_ref(),
                        &executor,
                        &mut cancel,
                    )
                    .await;
                }
            }
        }

        if let Some(ev) = events.as_ref() {
            let current_model = conn
                .info
                .config_options
                .iter()
                .find(|o| o.id == "model" || o.category == "model")
                .map(|o| o.current_value.clone())
                .filter(|m| !m.trim().is_empty());
            let ext_sid = if conn.info.acp_session_id != "default"
                && !conn.info.acp_session_id.trim().is_empty()
            {
                Some(conn.info.acp_session_id.clone())
            } else {
                None
            };
            if ext_sid.is_some() || current_model.is_some() {
                let _ = ev.send(AgentStreamEvent::SessionMeta {
                    external_session_id: ext_sid,
                    model: current_model,
                });
            }
        }

        let entry = AcpPoolEntry::new(Arc::new(Mutex::new(conn)));
        let evicted = {
            let mut map = self.conns.lock().await;
            let mut to_evict = None;
            if map.len() >= self.max_conns && !map.contains_key(&req.session_id) {
                let oldest_idle_key = map
                    .iter()
                    .filter(|(_, e)| !e.in_flight.load(Ordering::SeqCst))
                    .min_by_key(|(_, e)| e.last_used_ms.load(Ordering::SeqCst))
                    .map(|(k, _)| k.clone());
                if let Some(key) = oldest_idle_key {
                    to_evict = map.remove(&key);
                }
            }
            map.insert(req.session_id.clone(), entry.clone());
            to_evict
        };
        if let Some(old_entry) = evicted {
            let mut old_conn = old_entry.conn.lock().await;
            terminate_acp_child(&mut old_conn.child).await;
        }
        Ok(entry)
    }
}

/// Runs a single prompt turn using a temporary ACP connection (kept for backwards compatibility).
pub async fn run_acp_turn(
    req: &AgentTurnRequest,
    events: EventSender,
    executor: Arc<dyn ToolExecutor>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let mgr = AcpManager::new();
    let res = mgr.run_prompt(req, events, executor, cancel).await;
    mgr.close_session(&req.session_id).await;
    res
}

pub fn resolve_executable(
    bin: &str,
    prefix_dir: Option<&Path>,
    extra_env: &[(String, String)],
) -> PathBuf {
    if bin.contains('/') {
        return PathBuf::from(bin);
    }
    if let Some(prefix) = prefix_dir {
        let candidate = prefix.join("bin").join(bin);
        if candidate.symlink_metadata().is_ok() {
            return candidate;
        }
    }
    let path_env = extra_env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok());
    if let Some(path_str) = path_env {
        for dir in path_str.split(':') {
            if dir.is_empty() {
                continue;
            }
            let candidate = Path::new(dir).join(bin);
            if candidate.symlink_metadata().is_ok() {
                return candidate;
            }
        }
    }
    PathBuf::from(bin)
}

pub fn diagnose_spawn_error(bin: &str, resolved: &Path, err: &std::io::Error) -> String {
    if resolved.exists() {
        if let Ok(mut f) = std::fs::File::open(resolved) {
            let mut buf = [0u8; 256];
            if let Ok(n) = f.read(&mut buf) {
                let header = String::from_utf8_lossy(&buf[..n]);
                if let Some(rest) = header.strip_prefix("#!") {
                    let first_line = rest.lines().next().unwrap_or("");
                    if let Some(interp) = first_line.split_whitespace().next() {
                        if !Path::new(interp).exists() {
                            return format!(
                                "Cannot launch ACP binary '{bin}' ({}): shebang interpreter '{interp}' is missing. Install 'dash' in Settings -> Packages (or run 'pkg install dash').",
                                resolved.display()
                            );
                        }
                    }
                }
            }
        }
    }
    if err.kind() == std::io::ErrorKind::NotFound {
        if bin == "agy" || bin.ends_with("/agy") {
            return format!(
                "Cannot launch AGY CLI '{bin}' ({}): not found. Install it in Settings -> Engines -> AGY CLI.",
                resolved.display()
            );
        }
        return format!(
            "Cannot launch ACP binary '{bin}' ({}): not found. Install it in Settings -> Packages (e.g. 'opencode') or switch agent to Direct BYOK LLM.",
            resolved.display()
        );
    }
    format!(
        "Cannot launch ACP binary '{bin}' ({}): {err}. Check Settings -> Packages or switch agent to Direct BYOK LLM.",
        resolved.display()
    )
}

pub fn parse_session_options(result: &Value) -> Vec<AcpConfigOption> {
    let mut out = Vec::new();

    if let Some(arr) = result.get("configOptions").and_then(Value::as_array) {
        for item in arr {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string();
            let category = item
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string();
            let current_value = json_scalar_to_string(item.get("currentValue"));
            let mut choices = Vec::new();
            if let Some(opts) = item.get("options").and_then(Value::as_array) {
                for opt in opts {
                    if let Some(nested) = opt.get("options").and_then(Value::as_array) {
                        let group_name = opt
                            .get("name")
                            .or_else(|| opt.get("group"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        for sub in nested {
                            if let Some(c) = parse_choice(sub, &group_name) {
                                choices.push(c);
                            }
                        }
                    } else if let Some(c) = parse_choice(opt, "") {
                        choices.push(c);
                    }
                }
            }
            out.push(AcpConfigOption {
                id: id.to_string(),
                name,
                category,
                current_value,
                options: choices,
                transport: "config_option".into(),
            });
        }
    }

    let has_model = out.iter().any(|o| o.id == "model" || o.category == "model");
    if !has_model {
        if let Some(models) = result.get("models") {
            let current = models
                .get("currentModelId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut choices = Vec::new();
            if let Some(avail) = models.get("availableModels").and_then(Value::as_array) {
                for m in avail {
                    let Some(mid) = m.get("modelId").and_then(Value::as_str) else {
                        continue;
                    };
                    choices.push(AcpOptionChoice {
                        value: mid.to_string(),
                        name: m
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(mid)
                            .to_string(),
                        description: m
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        group: String::new(),
                    });
                }
            }
            if !choices.is_empty() || !current.is_empty() {
                out.push(AcpConfigOption {
                    id: "model".into(),
                    name: "Model".into(),
                    category: "model".into(),
                    current_value: current,
                    options: choices,
                    transport: "legacy_model".into(),
                });
            }
        }
    }

    let has_mode = out.iter().any(|o| o.id == "mode" || o.category == "mode");
    if !has_mode {
        if let Some(modes) = result.get("modes") {
            let current = modes
                .get("currentModeId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut choices = Vec::new();
            if let Some(avail) = modes.get("availableModes").and_then(Value::as_array) {
                for m in avail {
                    let Some(mid) = m.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    choices.push(AcpOptionChoice {
                        value: mid.to_string(),
                        name: m
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(mid)
                            .to_string(),
                        description: m
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        group: String::new(),
                    });
                }
            }
            if !choices.is_empty() || !current.is_empty() {
                out.push(AcpConfigOption {
                    id: "mode".into(),
                    name: "Mode".into(),
                    category: "mode".into(),
                    current_value: current,
                    options: choices,
                    transport: "legacy_mode".into(),
                });
            }
        }
    }

    out
}

fn parse_choice(val: &Value, group: &str) -> Option<AcpOptionChoice> {
    let raw_value = val.get("value")?;
    let value = json_scalar_to_string(Some(raw_value));
    if value.is_empty() {
        return None;
    }
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&value)
        .to_string();
    let description = val
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(AcpOptionChoice {
        value,
        name,
        description,
        group: group.to_string(),
    })
}

fn json_scalar_to_string(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

async fn apply_option_on_conn(
    conn: &mut AcpConnection,
    saisoe_session_id: &str,
    config_id: &str,
    value: &str,
    events: Option<&EventSender>,
    executor: &Arc<dyn ToolExecutor>,
    cancel: &mut watch::Receiver<bool>,
) -> Result<()> {
    let transport = conn
        .info
        .config_options
        .iter()
        .find(|o| o.id == config_id)
        .map(|o| o.transport.as_str())
        .unwrap_or("config_option")
        .to_string();

    let acp_sid = conn.info.acp_session_id.clone();

    let resp = match transport.as_str() {
        "legacy_model" => {
            let id = conn.alloc_id();
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/set_model",
                "params": { "sessionId": acp_sid, "modelId": value }
            });
            send_json_line(&mut conn.stdin, &req).await?;
            read_until_id_on_conn(conn, id, saisoe_session_id, events, executor, cancel)
                .await
                .map_err(|e| anyhow!("{e}"))?
        }
        "legacy_mode" => {
            let id = conn.alloc_id();
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/set_mode",
                "params": { "sessionId": acp_sid, "modeId": value }
            });
            send_json_line(&mut conn.stdin, &req).await?;
            read_until_id_on_conn(conn, id, saisoe_session_id, events, executor, cancel)
                .await
                .map_err(|e| anyhow!("{e}"))?
        }
        _ => {
            let id = conn.alloc_id();
            let req = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/set_config_option",
                "params": { "sessionId": acp_sid, "configId": config_id, "value": value }
            });
            send_json_line(&mut conn.stdin, &req).await?;
            match read_until_id_on_conn(conn, id, saisoe_session_id, events, executor, cancel).await
            {
                Ok(msg) => msg,
                Err(RpcError::JsonRpc { code: -32601, .. }) if config_id == "model" => {
                    let fid = conn.alloc_id();
                    let fallback = json!({
                        "jsonrpc": "2.0",
                        "id": fid,
                        "method": "session/set_model",
                        "params": { "sessionId": acp_sid, "modelId": value }
                    });
                    send_json_line(&mut conn.stdin, &fallback).await?;
                    read_until_id_on_conn(conn, fid, saisoe_session_id, events, executor, cancel)
                        .await
                        .map_err(|e| anyhow!("{e}"))?
                }
                Err(RpcError::JsonRpc { code: -32601, .. }) if config_id == "mode" => {
                    let fid = conn.alloc_id();
                    let fallback = json!({
                        "jsonrpc": "2.0",
                        "id": fid,
                        "method": "session/set_mode",
                        "params": { "sessionId": acp_sid, "modeId": value }
                    });
                    send_json_line(&mut conn.stdin, &fallback).await?;
                    read_until_id_on_conn(conn, fid, saisoe_session_id, events, executor, cancel)
                        .await
                        .map_err(|e| anyhow!("{e}"))?
                }
                Err(e) => return Err(anyhow!("{e}")),
            }
        }
    };

    if let Some(res_val) = resp.get("result") {
        if res_val
            .get("configOptions")
            .and_then(Value::as_array)
            .is_some()
        {
            conn.info.config_options = parse_session_options(res_val);
        }
    }

    // Always pin the selected value locally to guard against OpenCode stale-echo races.
    if let Some(opt) = conn
        .info
        .config_options
        .iter_mut()
        .find(|o| o.id == config_id)
    {
        opt.current_value = value.to_string();
    }
    Ok(())
}

#[derive(Debug)]
enum RpcError {
    Cancelled,
    IoOrExit(String),
    JsonRpc { code: i64, message: String },
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcError::Cancelled => write!(f, "turn cancelled by user"),
            RpcError::IoOrExit(m) => write!(f, "{m}"),
            RpcError::JsonRpc { code, message } => write!(f, "ACP error ({code}): {message}"),
        }
    }
}

async fn send_json_line(stdin: &mut ChildStdin, val: &Value) -> Result<()> {
    let line = format!("{}\n", serde_json::to_string(val)?);
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn read_until_id_on_conn(
    conn: &mut AcpConnection,
    expected_id: u64,
    saisoe_session_id: &str,
    events: Option<&EventSender>,
    executor: &Arc<dyn ToolExecutor>,
    cancel: &mut watch::Receiver<bool>,
) -> std::result::Result<Value, RpcError> {
    loop {
        let maybe_line = tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    return Err(RpcError::Cancelled);
                }
                continue;
            }
            res = conn.lines.next_line() => res.map_err(|e| RpcError::IoOrExit(e.to_string()))?
        };
        let Some(line) = maybe_line else {
            return Err(RpcError::IoOrExit(format!(
                "ACP agent exited before responding to request {expected_id}"
            )));
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                if let Some(ev) = events {
                    let _ = ev.send(AgentStreamEvent::Notice {
                        level: "info".into(),
                        text: trimmed.to_string(),
                    });
                }
                continue;
            }
        };

        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if method == "session/update" {
                handle_session_update(
                    msg.get("params"),
                    &mut conn.info.config_options,
                    &mut conn.tool_titles,
                    events,
                );
                continue;
            }
            if method == "session/request_permission" {
                let req_id = msg.get("id").cloned().unwrap_or(json!(null));
                let params = msg.get("params").cloned().unwrap_or(json!({}));
                let tool_name = params
                    .pointer("/toolCall/title")
                    .or_else(|| params.pointer("/toolCall/name"))
                    .and_then(Value::as_str)
                    .unwrap_or("acp_tool")
                    .to_string();
                let summary = format!("ACP permission request for `{tool_name}`");
                let approved = executor
                    .request_permission(
                        saisoe_session_id,
                        &tool_name,
                        &summary,
                        params.clone(),
                        cancel.clone(),
                    )
                    .await;
                let option_id = select_permission_option(&params, approved);
                let reply = if let Some(oid) = option_id {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "outcome": { "outcome": "selected", "optionId": oid }
                        }
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "outcome": { "outcome": "cancelled" }
                        }
                    })
                };
                send_json_line(&mut conn.stdin, &reply)
                    .await
                    .map_err(|e| RpcError::IoOrExit(e.to_string()))?;
                continue;
            }
        }

        if msg.get("id").and_then(Value::as_u64) == Some(expected_id) {
            if let Some(err) = msg.get("error") {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| err.to_string());
                return Err(RpcError::JsonRpc { code, message });
            }
            return Ok(msg);
        }
    }
}

fn select_permission_option(params: &Value, approved: bool) -> Option<String> {
    let options = params.get("options")?.as_array()?;
    let target_kind = if approved { "allow" } else { "reject" };
    for opt in options {
        let kind = opt.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind.contains(target_kind) {
            if let Some(id) = opt.get("optionId").and_then(Value::as_str) {
                return Some(id.to_string());
            }
        }
    }
    if approved {
        options
            .first()
            .and_then(|o| o.get("optionId"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    } else {
        None
    }
}

fn is_generic_tool_label(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "" | "tool"
            | "execute"
            | "read"
            | "edit"
            | "other"
            | "search"
            | "think"
            | "fetch"
            | "acp_tool"
    )
}

fn format_diff_preview(path: &str, old_text: &str, new_text: &str) -> String {
    let mut out = format!("--- a/{path}\n+++ b/{path}");
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let max_lines = 40;
    for l in old_lines.iter().take(max_lines) {
        out.push_str("\n-");
        out.push_str(l);
    }
    if old_lines.len() > max_lines {
        out.push_str(&format!(
            "\n- ... ({} more lines)",
            old_lines.len() - max_lines
        ));
    }
    for l in new_lines.iter().take(max_lines) {
        out.push_str("\n+");
        out.push_str(l);
    }
    if new_lines.len() > max_lines {
        out.push_str(&format!(
            "\n+ ... ({} more lines)",
            new_lines.len() - max_lines
        ));
    }
    out
}

fn format_acp_tool_output(update: &Value) -> String {
    if let Some(items) = update.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for item in items {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            if item_type == "diff"
                || (item.get("path").is_some()
                    && (item.get("newText").is_some() || item.get("oldText").is_some()))
            {
                let path = item.get("path").and_then(Value::as_str).unwrap_or("file");
                let old_text = item.get("oldText").and_then(Value::as_str).unwrap_or("");
                let new_text = item.get("newText").and_then(Value::as_str).unwrap_or("");
                parts.push(format_diff_preview(path, old_text, new_text));
            } else if let Some(text) = item
                .pointer("/content/text")
                .or_else(|| item.get("text"))
                .and_then(Value::as_str)
            {
                if !text.is_empty() {
                    parts.push(text.to_string());
                }
            }
        }
        if !parts.is_empty() {
            return parts.join("\n\n");
        }
    }

    match update.get("rawOutput") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => {
            for key in ["output", "text"] {
                if let Some(s) = map.get(key).and_then(Value::as_str) {
                    return s.to_string();
                }
            }
            let stdout = map.get("stdout").and_then(Value::as_str).unwrap_or("");
            let stderr = map.get("stderr").and_then(Value::as_str).unwrap_or("");
            if !stdout.is_empty() || !stderr.is_empty() {
                let mut combined = String::new();
                if !stdout.is_empty() {
                    combined.push_str(stdout);
                }
                if !stderr.is_empty() {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str(stderr);
                }
                return combined;
            }
            serde_json::to_string_pretty(&Value::Object(map.clone()))
                .unwrap_or_else(|_| Value::Object(map.clone()).to_string())
        }
        Some(Value::Null) | None => String::new(),
        Some(other) => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn enrich_tool_args(update: &Value) -> Value {
    let mut args = match update.get("rawInput") {
        Some(v) if !v.is_null() => v.clone(),
        _ => json!({}),
    };
    if let Value::Object(ref mut map) = args {
        if map.is_empty() {
            if let Some(locs) = update.get("locations").and_then(Value::as_array) {
                if !locs.is_empty() {
                    map.insert("locations".into(), Value::Array(locs.clone()));
                }
            }
        }
    }
    args
}

fn pick_tool_label(update: &Value) -> Option<String> {
    for key in ["title", "name", "kind"] {
        if let Some(s) = update.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn handle_session_update(
    params: Option<&Value>,
    config_options: &mut Vec<AcpConfigOption>,
    tool_titles: &mut HashMap<String, String>,
    events: Option<&EventSender>,
) {
    let Some(update) = params.and_then(|p| p.get("update")) else {
        return;
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "config_option_update" => {
            if update
                .get("configOptions")
                .and_then(Value::as_array)
                .is_some()
            {
                *config_options = parse_session_options(update);
            }
        }
        "current_mode_update" => {
            if let Some(mode_id) = update
                .get("currentModeId")
                .or_else(|| update.get("modeId"))
                .and_then(Value::as_str)
            {
                if let Some(opt) = config_options
                    .iter_mut()
                    .find(|o| o.id == "mode" || o.category == "mode")
                {
                    opt.current_value = mode_id.to_string();
                }
            }
        }
        "agent_message_chunk" => {
            if let (Some(ev), Some(text)) = (
                events,
                update.pointer("/content/text").and_then(Value::as_str),
            ) {
                let _ = ev.send(AgentStreamEvent::Text(text.to_string()));
            }
        }
        "agent_thought_chunk" => {
            if let (Some(ev), Some(text)) = (
                events,
                update.pointer("/content/text").and_then(Value::as_str),
            ) {
                let _ = ev.send(AgentStreamEvent::Thinking(text.to_string()));
            }
        }
        "tool_call" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_string();
            let tool_name = pick_tool_label(update).unwrap_or_else(|| "tool".into());
            tool_titles.insert(call_id.clone(), tool_name.clone());
            if let Some(ev) = events {
                let args = enrich_tool_args(update);
                let _ = ev.send(AgentStreamEvent::ToolCall {
                    call_id,
                    tool_name,
                    args,
                });
            }
        }
        "tool_call_update" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_string();
            let new_title = update
                .get("title")
                .or_else(|| update.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(t) = new_title {
                let should_replace = match tool_titles.get(&call_id) {
                    None => true,
                    Some(existing) => is_generic_tool_label(existing) || !is_generic_tool_label(t),
                };
                if should_replace {
                    tool_titles.insert(call_id.clone(), t.to_string());
                }
            }
            let resolved_title = tool_titles
                .get(&call_id)
                .cloned()
                .or_else(|| new_title.map(ToOwned::to_owned))
                .unwrap_or_else(|| "tool".into());

            if let Some(ev) = events {
                let status = update.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "completed" || status == "failed" {
                    let output = format_acp_tool_output(update);
                    let _ = ev.send(AgentStreamEvent::ToolResult {
                        call_id,
                        tool_name: resolved_title,
                        output,
                        is_error: status == "failed",
                    });
                } else {
                    let args = enrich_tool_args(update);
                    let has_args = args.as_object().map(|m| !m.is_empty()).unwrap_or(false);
                    let has_rich_title = new_title
                        .map(|t| !is_generic_tool_label(t))
                        .unwrap_or(false);
                    if has_args || has_rich_title {
                        let _ = ev.send(AgentStreamEvent::ToolCall {
                            call_id,
                            tool_name: resolved_title,
                            args,
                        });
                    }
                }
            }
        }
        "plan" => {
            if let (Some(ev), Some(entries)) =
                (events, update.get("entries").and_then(Value::as_array))
            {
                let mut lines = Vec::new();
                for entry in entries {
                    let content = entry
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if content.is_empty() {
                        continue;
                    }
                    let st = entry
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending");
                    let box_mark = match st {
                        "completed" | "done" => "[x]",
                        _ => "[ ]",
                    };
                    if st == "in_progress" {
                        lines.push(format!("- {box_mark} **{content}**"));
                    } else {
                        lines.push(format!("- {box_mark} {content}"));
                    }
                }
                if !lines.is_empty() {
                    let _ = ev.send(AgentStreamEvent::Notice {
                        level: "info".into(),
                        text: format!("**Plan**\n{}", lines.join("\n")),
                    });
                }
            }
        }
        _ => {}
    }
}

struct NoopExecutor;

#[async_trait::async_trait]
impl ToolExecutor for NoopExecutor {
    async fn execute_tool(
        &self,
        _session_id: &str,
        _tool_name: &str,
        _args: Value,
        _cancel: watch::Receiver<bool>,
    ) -> crate::ToolExecutionResult {
        crate::ToolExecutionResult {
            output: String::new(),
            is_error: true,
        }
    }

    async fn request_permission(
        &self,
        _session_id: &str,
        _tool_name: &str,
        _summary: &str,
        _args: Value,
        _cancel: watch::Receiver<bool>,
    ) -> bool {
        false
    }
}

pub fn split_command(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for ch in cmd.chars() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ' ' | '\t' if !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolExecutionResult;
    use async_trait::async_trait;
    use tokio::sync::mpsc;

    #[test]
    fn acp_stderr_is_summarised_for_chat() {
        // MCP failure stack dumps become one short notice per server.
        let line = r#"timestamp=2027 level=WARN message="mcp connect failed" server=memory status.error="Connection closed: MCP server process exited with code 126: sh: 1: mcp-server-memory: Permission denied""#;
        assert_eq!(
            classify_acp_stderr(line).unwrap(),
            "MCP server 'memory' failed to start; continuing without it. Check Settings -> MCP."
        );
        // Routine engine logs stay out of chat.
        assert!(classify_acp_stderr(
            "ERROR: logging before google.Init: server_zerog.go:64] Initialized Android local timezone to Asia/Jakarta"
        )
        .is_none());
        assert!(classify_acp_stderr("timestamp=x level=INFO message=ready").is_none());
        assert!(classify_acp_stderr("timestamp=x level=WARN message=slow").is_none());
        // OpenCode watcher EACCES on Android ancestors stays out.
        assert!(classify_acp_stderr(
            r#"timestamp=x level=ERROR message="failed to watch directory" path=/storage error="EACCES: permission denied, watch '/storage'""#
        )
        .is_none());
        // Real errors surface, truncated.
        let long = format!("level=ERROR {}", "x".repeat(400));
        assert!(classify_acp_stderr(&long).unwrap().len() <= 223);
    }

    struct DummyExec;
    #[async_trait]
    impl ToolExecutor for DummyExec {
        async fn execute_tool(
            &self,
            _sid: &str,
            _name: &str,
            _args: Value,
            _cancel: watch::Receiver<bool>,
        ) -> ToolExecutionResult {
            ToolExecutionResult {
                output: "ok".into(),
                is_error: false,
            }
        }
        async fn request_permission(
            &self,
            _sid: &str,
            _name: &str,
            _summary: &str,
            _args: Value,
            _cancel: watch::Receiver<bool>,
        ) -> bool {
            true
        }
    }

    fn base_req(session_id: &str, command: String) -> AgentTurnRequest {
        AgentTurnRequest {
            session_id: session_id.into(),
            project_id: "p1".into(),
            worktree_path: PathBuf::from("/tmp"),
            project_root: PathBuf::from("/tmp"),
            prompt: "hi".into(),
            provider: "opencode".into(),
            model: "default".into(),
            command: Some(command),
            system_preamble: String::new(),
            secrets: HashMap::new(),
            prefix_dir: None,
            extra_env: vec![],
            daemon_url: "http://127.0.0.1:1".into(),
            daemon_token: "tok".into(),
            saisoe_ctl_path: None,
            auto_approve: false,
            resume_session_id: None,
            history: vec![],
            max_turns: 4,
        }
    }

    #[tokio::test]
    async fn acp_stdio_handshake_stream_and_permission() {
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-test-1"}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_thought_chunk","content":{"text":"Checking..."}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"toolCall":{"title":"bash"},"options":[{"optionId":"allow_once","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]}}), flush=True)
        perm = json.loads(sys.stdin.readline())
        assert perm["result"]["outcome"]["optionId"] == "allow_once"
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Hello from ACP!"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
        break
"#;
        let cmd = format!("python3 -c '{script}'");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let req = base_req("s1", cmd);
        run_acp_turn(&req, tx, Arc::new(DummyExec), crx)
            .await
            .unwrap();
        let mut saw_text = false;
        let mut saw_thought = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentStreamEvent::Text(t) if t.contains("Hello from ACP!") => saw_text = true,
                AgentStreamEvent::Thinking(t) if t.contains("Checking") => saw_thought = true,
                _ => {}
            }
        }
        assert!(saw_text && saw_thought);
    }

    #[tokio::test]
    async fn acp_persistent_session_config_options_and_multi_turn() {
        let script = r#"
import sys, json, os
pid = os.getpid()
turns = 0
state = {"model": "opencode/free-a", "mode": "build"}
def opts():
    return [
        {
            "id": "model", "name": "Model", "category": "model",
            "currentValue": state["model"],
            "options": [
                {"name": "OpenCode Free", "options": [
                    {"value": "opencode/free-a", "name": "Free Alpha"},
                    {"value": "opencode/free-b", "name": "Free Beta"}
                ]}
            ]
        },
        {
            "id": "mode", "name": "Mode", "category": "mode",
            "currentValue": state["mode"],
            "options": [
                {"value": "build", "name": "Build"},
                {"value": "plan", "name": "Plan"}
            ]
        }
    ]
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"mock-opencode"}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"p-1","configOptions":opts()}}), flush=True)
    elif m == "session/set_config_option":
        cid = msg["params"]["configId"]
        val = msg["params"]["value"]
        state[cid] = val
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"configOptions":opts()}}), flush=True)
    elif m == "session/prompt":
        turns += 1
        out = f"pid={pid} turn={turns} model={state[\"model\"]} mode={state[\"mode\"]}"
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":out}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#;
        // Avoid escaped double quotes inside Python f-string
        let script = script
            .replace(r#"state[\"model\"]"#, "state['model']")
            .replace(r#"state[\"mode\"]"#, "state['mode']");
        let script_path =
            std::env::temp_dir().join(format!("saisoe-mock-acp-{}.py", uuid::Uuid::new_v4()));
        std::fs::write(&script_path, &script).unwrap();
        let cmd = format!("python3 {}", script_path.display());
        let mgr = AcpManager::new();
        let (_ctx, crx) = watch::channel(false);
        let req = base_req("persist-1", cmd);
        let info = mgr
            .ensure_connected(&req, Arc::new(DummyExec), crx.clone())
            .await
            .unwrap();
        assert_eq!(info.agent_name, "mock-opencode");
        assert_eq!(info.config_options.len(), 2);
        assert_eq!(info.config_options[0].options[0].group, "OpenCode Free");

        let updated = mgr
            .set_option("persist-1", "model", "opencode/free-b")
            .await
            .unwrap();
        assert_eq!(updated.config_options[0].current_value, "opencode/free-b");
        let updated = mgr.set_option("persist-1", "mode", "plan").await.unwrap();
        assert_eq!(updated.config_options[1].current_value, "plan");

        let (tx1, mut rx1) = mpsc::unbounded_channel();
        mgr.run_prompt(&req, tx1, Arc::new(DummyExec), crx.clone())
            .await
            .unwrap();
        let mut t1 = String::new();
        while let Ok(ev) = rx1.try_recv() {
            if let AgentStreamEvent::Text(s) = ev {
                t1.push_str(&s);
            }
        }
        assert!(
            t1.contains("turn=1")
                && t1.contains("model=opencode/free-b")
                && t1.contains("mode=plan")
        );

        let (tx2, mut rx2) = mpsc::unbounded_channel();
        mgr.run_prompt(&req, tx2, Arc::new(DummyExec), crx)
            .await
            .unwrap();
        let mut t2 = String::new();
        while let Ok(ev) = rx2.try_recv() {
            if let AgentStreamEvent::Text(s) = ev {
                t2.push_str(&s);
            }
        }
        let pid1 = t1.split_whitespace().next().unwrap();
        let pid2 = t2.split_whitespace().next().unwrap();
        assert_eq!(
            pid1, pid2,
            "ACP child process must stay persistent across turns"
        );
        assert!(t2.contains("turn=2"));
        mgr.close_session("persist-1").await;
        let _ = std::fs::remove_file(&script_path);
    }

    #[tokio::test]
    async fn acp_legacy_models_and_modes_fallback() {
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "sessionId":"leg-1",
            "models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"M1"},{"modelId":"m2","name":"M2"}]},
            "modes":{"currentModeId":"ask","availableModes":[{"id":"ask","name":"Ask"},{"id":"code","name":"Code"}]}
        }}), flush=True)
    elif m == "session/set_model":
        assert msg["params"]["modelId"] == "m2"
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
    elif m == "session/set_mode":
        assert msg["params"]["modeId"] == "code"
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
"#;
        let cmd = format!("python3 -c '{script}'");
        let mgr = AcpManager::new();
        let (_ctx, crx) = watch::channel(false);
        let req = base_req("leg-s1", cmd);
        let info = mgr
            .ensure_connected(&req, Arc::new(DummyExec), crx)
            .await
            .unwrap();
        assert_eq!(info.config_options[0].transport, "legacy_model");
        assert_eq!(info.config_options[1].transport, "legacy_mode");
        let u1 = mgr.set_option("leg-s1", "model", "m2").await.unwrap();
        assert_eq!(u1.config_options[0].current_value, "m2");
        let u2 = mgr.set_option("leg-s1", "mode", "code").await.unwrap();
        assert_eq!(u2.config_options[1].current_value, "code");
        mgr.close_session("leg-s1").await;
    }

    #[tokio::test]
    async fn acp_diagnoses_missing_shebang_interpreter() {
        let path =
            std::env::temp_dir().join(format!("saisoe-bad-shebang-{}.sh", uuid::Uuid::new_v4()));
        std::fs::write(&path, "#!/nonexistent/path/to/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let (tx, _rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let req = base_req("bad-sh", path.to_string_lossy().to_string());
        let err = run_acp_turn(&req, tx, Arc::new(DummyExec), crx)
            .await
            .unwrap_err();
        let msg = err.to_string();
        let _ = std::fs::remove_file(&path);
        assert!(
            msg.contains("shebang interpreter '/nonexistent/path/to/sh' is missing"),
            "got: {msg}"
        );
        assert!(
            msg.contains("dash"),
            "expected dash install hint, got: {msg}"
        );
    }

    #[tokio::test]
    async fn acp_resumes_saved_session_and_formats_tool_updates() {
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif m == "session/resume":
        sid = msg["params"]["sessionId"]
        if sid == "ses_saved_ok":
            # Simulate OpenCode bug #42442 omitting sessionId in resume response
            print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"configOptions":[]}}), flush=True)
        else:
            print(json.dumps({"jsonrpc":"2.0","id":mid,"error":{"code":-32004,"message":"not found"}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"ses_fallback_new","configOptions":[]}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"c1","kind":"execute","title":"execute"}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"in_progress","title":"ls -la src","rawInput":{"command":"ls -la src"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","rawOutput":"main.rs\nlib.rs"}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"c2","status":"completed","content":[{"type":"diff","path":"src/main.rs","oldText":"old()","newText":"new()"}]}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"plan","entries":[{"content":"Inspect repo","status":"completed"},{"content":"Write patch","status":"in_progress"}]}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#;
        let script_path =
            std::env::temp_dir().join(format!("saisoe-resume-acp-{}.py", uuid::Uuid::new_v4()));
        std::fs::write(&script_path, script).unwrap();
        let cmd = format!("python3 {}", script_path.display());

        let mgr = AcpManager::new();
        let (_ctx, crx) = watch::channel(false);

        // Case 1: session/resume succeeds even without echoed sessionId
        let mut req1 = base_req("res-1", cmd.clone());
        req1.resume_session_id = Some("ses_saved_ok".into());
        let info1 = mgr
            .ensure_connected(&req1, Arc::new(DummyExec), crx.clone())
            .await
            .unwrap();
        assert_eq!(info1.acp_session_id, "ses_saved_ok");

        let (tx, mut rx) = mpsc::unbounded_channel();
        mgr.run_prompt(&req1, tx, Arc::new(DummyExec), crx.clone())
            .await
            .unwrap();
        let mut saw_meta = false;
        let mut saw_enriched_call = false;
        let mut saw_clean_output = false;
        let mut saw_diff = false;
        let mut saw_plan = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentStreamEvent::SessionMeta {
                    external_session_id,
                    ..
                } => {
                    if external_session_id.as_deref() == Some("ses_saved_ok") {
                        saw_meta = true;
                    }
                }
                AgentStreamEvent::ToolCall {
                    call_id, tool_name, ..
                } => {
                    if call_id == "c1" && tool_name == "ls -la src" {
                        saw_enriched_call = true;
                    }
                }
                AgentStreamEvent::ToolResult {
                    call_id,
                    tool_name,
                    output,
                    ..
                } => {
                    if call_id == "c1" && tool_name == "ls -la src" && output == "main.rs\nlib.rs" {
                        saw_clean_output = true;
                    }
                    if call_id == "c2"
                        && output.contains("--- a/src/main.rs")
                        && output.contains("+new()")
                    {
                        saw_diff = true;
                    }
                }
                AgentStreamEvent::Notice { text, .. } => {
                    if text.contains("- [x] Inspect repo") && text.contains("- [ ] **Write patch**")
                    {
                        saw_plan = true;
                    }
                }
                _ => {}
            }
        }
        assert!(
            saw_meta,
            "expected SessionMeta with preserved saved session id"
        );
        assert!(saw_enriched_call, "expected enriched tool_call title");
        assert!(
            saw_clean_output,
            "expected unescaped tool_result text preserving title"
        );
        assert!(saw_diff, "expected diff block formatting");
        assert!(saw_plan, "expected plan checklist notice");
        mgr.close_session("res-1").await;

        // Case 2: session/resume fails -> falls back to session/new
        let mut req2 = base_req("res-2", cmd);
        req2.resume_session_id = Some("ses_missing".into());
        let info2 = mgr
            .ensure_connected(&req2, Arc::new(DummyExec), crx)
            .await
            .unwrap();
        assert_eq!(info2.acp_session_id, "ses_fallback_new");
        mgr.close_session("res-2").await;

        let _ = std::fs::remove_file(&script_path);
    }

    fn write_minimal_mock_acp(tag: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path =
            std::env::temp_dir().join(format!("saisoe-mock-acp-{tag}-{}.py", uuid::Uuid::new_v4()));
        let script = r#"#!/usr/bin/env python3
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"mock-pool"}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"sid-pool","configOptions":[]}}), flush=True)
    elif method == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#;
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn acp_pool_evicts_oldest_idle_when_at_capacity() {
        let script = write_minimal_mock_acp("lru");
        let cmd = format!("python3 {}", script.display());
        let mgr = AcpManager::with_limits(2, Duration::from_secs(60));
        let (_ctx, crx) = watch::channel(false);

        mgr.ensure_connected(
            &base_req("p1", cmd.clone()),
            Arc::new(DummyExec),
            crx.clone(),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        mgr.ensure_connected(
            &base_req("p2", cmd.clone()),
            Arc::new(DummyExec),
            crx.clone(),
        )
        .await
        .unwrap();
        assert_eq!(mgr.pool_len().await, 2);

        // Touch p1 so p2 becomes oldest idle.
        tokio::time::sleep(Duration::from_millis(20)).await;
        mgr.ensure_connected(
            &base_req("p1", cmd.clone()),
            Arc::new(DummyExec),
            crx.clone(),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Inserting p3 should evict p2 (oldest idle), keeping p1 and p3.
        mgr.ensure_connected(&base_req("p3", cmd), Arc::new(DummyExec), crx)
            .await
            .unwrap();
        assert_eq!(mgr.pool_len().await, 2);
        assert!(
            mgr.has_session("p1").await,
            "p1 should stay (most recently used)"
        );
        assert!(
            !mgr.has_session("p2").await,
            "p2 should be evicted as oldest idle"
        );
        assert!(mgr.has_session("p3").await, "p3 should be present");

        mgr.close_all().await;
        let _ = std::fs::remove_file(&script);
    }

    #[tokio::test]
    async fn acp_reap_idle_closes_stale_connections() {
        let script = write_minimal_mock_acp("reap");
        let cmd = format!("python3 {}", script.display());
        let mgr = AcpManager::with_limits(3, Duration::from_millis(80));
        let (_ctx, crx) = watch::channel(false);

        mgr.ensure_connected(&base_req("r1", cmd), Arc::new(DummyExec), crx)
            .await
            .unwrap();
        assert_eq!(mgr.pool_len().await, 1);

        // Not yet expired.
        assert_eq!(mgr.reap_idle().await, 0);
        assert_eq!(mgr.pool_len().await, 1);

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(mgr.reap_idle().await, 1);
        assert_eq!(mgr.pool_len().await, 0);

        let _ = std::fs::remove_file(&script);
    }
}
