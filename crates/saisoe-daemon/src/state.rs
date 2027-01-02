use crate::auth::AuthState;
use saisoe_core::{AgentKind, ApprovalItem, CanonicalEvent, DbHandle, HandoffPacket, Session};
use saisoe_pty::PtyManager;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot, watch, OwnedMutexGuard, RwLock};

/// Every saved provider setting the daemon accepts from Settings / the vault.
/// Includes non-secret values (base URLs, the 9router model) so they persist
/// the same way keys do. `OLLAMA_HOST` is the legacy name for the Ollama
/// address; `OLLAMA_BASE_URL` is what the UI writes now.
pub const KNOWN_SECRET_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "OLLAMA_HOST",
    "OLLAMA_BASE_URL",
    "OLLAMA_API_KEY",
    crate::nine_router::KEY_BASE_URL,
    crate::nine_router::KEY_API_KEY,
    crate::nine_router::KEY_MODEL,
    // NVIDIA NIM backup keys/model. Daemon-only: never handed to an engine
    // or terminal environment (see TERMINAL_SECRET_KEYS).
    crate::nvidia_proxy::KEY_NVIDIA_API_KEYS,
    crate::nvidia_proxy::KEY_NVIDIA_MODEL,
    // Connectors tab (GitHub/Cloudflare). Tokens are injected into
    // sessions as GH_TOKEN/GITHUB_TOKEN/CLOUDFLARE_* by child_env,
    // never written to config files; label/last-test are status only.
    crate::connectors::KEY_GITHUB_TOKEN,
    crate::connectors::KEY_GITHUB_LABEL,
    crate::connectors::KEY_GITHUB_LAST_TEST,
    crate::connectors::KEY_CLOUDFLARE_TOKEN,
    crate::connectors::KEY_CLOUDFLARE_ACCOUNT_ID,
    crate::connectors::KEY_CLOUDFLARE_LABEL,
    crate::connectors::KEY_CLOUDFLARE_LAST_TEST,
    crate::connectors::KEY_GITHUB_ACCESS,
    crate::connectors::KEY_CLOUDFLARE_ACCESS,
    // Offline GGUF preset toggle/model (non-secret; overrides the
    // 9router preset while active, Buddy settings stay untouched).
    crate::offline::KEY_OFFLINE_ACTIVE,
    crate::offline::KEY_OFFLINE_MODEL,
    crate::offline::KEY_OFFLINE_MODE,
];

/// Saved settings the user's own terminal may see: everything except the
/// NVIDIA backup keys, which only the daemon proxy may use.
pub const TERMINAL_SECRET_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "OLLAMA_HOST",
    "OLLAMA_BASE_URL",
    "OLLAMA_API_KEY",
    crate::nine_router::KEY_BASE_URL,
    crate::nine_router::KEY_API_KEY,
    crate::nine_router::KEY_MODEL,
];

/// Keys for engines that can use a model from any provider, including the
/// 9router preset. The preset address/model are not included: engine configs
/// already carry them, only the key is referenced from the environment.
const MULTI_PROVIDER_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "OLLAMA_HOST",
    "OLLAMA_BASE_URL",
    "OLLAMA_API_KEY",
    crate::nine_router::KEY_API_KEY,
];

/// Same, without the 9router key, for engines the preset does not cover.
const MULTI_PROVIDER_KEYS_NO_NINE_ROUTER: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "OLLAMA_HOST",
    "OLLAMA_BASE_URL",
    "OLLAMA_API_KEY",
];

/// Saved settings an engine gets in its environment. Engines tied to one provider get
/// only that provider's key. The others can use a model from any provider, so they get
/// the multi-provider set. The 9router key only goes to engines the preset covers.
pub fn engine_secret_keys(kind: &AgentKind) -> &'static [&'static str] {
    match kind {
        AgentKind::ClaudeBridge => &["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"],
        AgentKind::AgyCli => &["GEMINI_API_KEY"],
        AgentKind::CodexCli => &["OPENAI_API_KEY", crate::nine_router::KEY_API_KEY],
        // The daemon calls the provider itself; the agent's shell commands need no key.
        AgentKind::DirectLlm => &[],
        AgentKind::OpenCodeAcp => MULTI_PROVIDER_KEYS,
        AgentKind::GenericAcp => MULTI_PROVIDER_KEYS_NO_NINE_ROUTER,
        // The user's own shell may launch any engine by hand.
        AgentKind::PtyTerminal => TERMINAL_SECRET_KEYS,
        AgentKind::RemovedCli => &[],
    }
}

/// The engine a terminal command runs, if it is a known engine binary.
pub fn terminal_agent_kind(command: &str) -> Option<AgentKind> {
    let program = command.split_whitespace().next().unwrap_or_default();
    match program.rsplit('/').next().unwrap_or_default() {
        "claude" => Some(AgentKind::ClaudeBridge),
        "agy" | "antigravity" => Some(AgentKind::AgyCli),
        "codex" => Some(AgentKind::CodexCli),
        "opencode" => Some(AgentKind::OpenCodeAcp),
        _ => None,
    }
}

/// Keys for a terminal running `command`: an engine's own keys, or all for a plain shell.
pub fn terminal_secret_keys(command: &str) -> &'static [&'static str] {
    match terminal_agent_kind(command) {
        Some(kind) => engine_secret_keys(&kind),
        None => TERMINAL_SECRET_KEYS,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsBroadcast {
    SessionUpdated {
        session: Session,
    },
    EventAppended {
        event: CanonicalEvent,
    },
    ApprovalCreated {
        approval: ApprovalItem,
    },
    ApprovalResolved {
        approval: ApprovalItem,
    },
    HandoffCreated {
        handoff: HandoffPacket,
    },
    BoardUpdated {
        project_id: String,
        doc: String,
    },
    PkgLog {
        job_id: String,
        line: String,
        done: bool,
        error: Option<String>,
    },
    OpenExternalUrl {
        url: String,
    },
    BrowserCommand {
        id: String,
        action: String,
    },
    StreamDelta {
        session_id: String,
        kind: String,
        delta: String,
    },
    OtaProgress {
        target: String,
        stage: String,
        percent: u8,
        message: String,
    },
}

struct ActiveTurn {
    id: u64,
    cancel: watch::Sender<bool>,
}

/// Keeps at most one agent process driving each session, whether it was started
/// by a chat turn or by a terminal that resumes the same conversation.
#[derive(Clone, Default)]
pub struct SessionRuns {
    next_id: Arc<AtomicU64>,
    turns: Arc<Mutex<HashMap<String, ActiveTurn>>>,
    locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    tuis: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// Held while terminal transcripts are copied, so that no line is copied twice.
    pub transcript_lock: Arc<tokio::sync::Mutex<()>>,
}

impl SessionRuns {
    /// Cancels the session's current turn, if any, and registers a new one.
    pub fn begin_turn(&self, session_id: &str) -> (u64, watch::Receiver<bool>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (cancel, cancel_rx) = watch::channel(false);
        let previous = self
            .turns
            .lock()
            .unwrap()
            .insert(session_id.to_string(), ActiveTurn { id, cancel });
        if let Some(previous) = previous {
            let _ = previous.cancel.send(true);
        }
        (id, cancel_rx)
    }

    /// Unregisters a finished turn. Returns `false` when a newer turn has already
    /// replaced it, in which case the newer turn owns the session status.
    pub fn finish_turn(&self, session_id: &str, turn_id: u64) -> bool {
        let mut turns = self.turns.lock().unwrap();
        if turns.get(session_id).is_some_and(|t| t.id == turn_id) {
            turns.remove(session_id);
            return true;
        }
        false
    }

    pub fn cancel(&self, session_id: &str) -> bool {
        match self.turns.lock().unwrap().get(session_id) {
            Some(turn) => {
                let _ = turn.cancel.send(true);
                true
            }
            None => false,
        }
    }

    pub fn active_count(&self) -> usize {
        self.turns.lock().unwrap().len()
    }

    /// Lock for opening the session's agent in a terminal, or `None` while chat is using it.
    /// A finished turn is reported just before its lock is released, so wait that out.
    pub async fn lock_for_terminal(&self, session_id: &str) -> Option<OwnedMutexGuard<()>> {
        if self.turns.lock().unwrap().contains_key(session_id) {
            return None;
        }
        tokio::time::timeout(
            Duration::from_secs(2),
            self.lock_for(session_id).lock_owned(),
        )
        .await
        .ok()
    }

    /// Lock held for as long as an agent process may be running for the session.
    pub fn lock_for(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .clone()
    }

    pub fn register_tui(&self, session_id: &str, pty_id: &str) {
        self.tuis
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(pty_id.to_string());
    }

    pub fn take_tuis(&self, session_id: &str) -> Vec<String> {
        self.tuis
            .lock()
            .unwrap()
            .remove(session_id)
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: DbHandle,
    pub pty: PtyManager,
    pub auth: AuthState,
    pub data_dir: PathBuf,
    pub prefix_dir: PathBuf,
    pub web_dir: PathBuf,
    pub target_pkg: String,
    pub daemon_url: String,
    pub saisoe_ctl_path: Option<PathBuf>,
    pub event_tx: broadcast::Sender<WsBroadcast>,
    pub secrets: Arc<RwLock<HashMap<String, String>>>,
    pub runs: SessionRuns,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    pub max_workers: Arc<RwLock<usize>>,
    pub acp: saisoe_agents::AcpManager,
    pub ota_last_check: Arc<RwLock<Option<crate::ota::OtaCheckResult>>>,
    pub ota_last_error: Arc<RwLock<Option<String>>>,
    pub ota_downloaded_apk: Arc<RwLock<Option<crate::ota::DownloadedApkInfo>>>,
    /// Round-robin/cooldown state for the NVIDIA NIM backup keys.
    pub nvidia_pool: Arc<crate::nvidia_proxy::KeyPool>,
    pub browser: Arc<crate::browser::BrowserHub>,
    pub nine_router_service: Arc<crate::nine_router_service::NineRouterService>,
    pub offline_service: Arc<crate::offline::OfflineService>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbHandle,
        pty: PtyManager,
        auth: AuthState,
        data_dir: PathBuf,
        prefix_dir: PathBuf,
        web_dir: PathBuf,
        target_pkg: String,
        daemon_url: String,
        saisoe_ctl_path: Option<PathBuf>,
        max_workers: usize,
    ) -> Self {
        let mut initial_secrets = HashMap::new();
        for key in KNOWN_SECRET_KEYS {
            if let Ok(v) = std::env::var(key) {
                if !v.trim().is_empty() {
                    initial_secrets.insert((*key).to_string(), v.trim().to_string());
                }
            }
        }
        // Legacy Ollama address saved under OLLAMA_HOST feeds OLLAMA_BASE_URL.
        if !initial_secrets.contains_key("OLLAMA_BASE_URL") {
            if let Some(host) = initial_secrets.get("OLLAMA_HOST").cloned() {
                initial_secrets.insert("OLLAMA_BASE_URL".into(), host);
            }
        }
        // MCP env/header values saved in the Android vault return as daemon
        // env (MCPENV_<id>__<NAME> / MCPHDR_<id>__<NAME>).
        for (key, value) in std::env::vars() {
            if (key.starts_with(crate::mcp_skills::ENV_SECRET_PREFIX)
                || key.starts_with(crate::mcp_skills::HDR_SECRET_PREFIX))
                && !value.trim().is_empty()
            {
                initial_secrets.insert(key, value);
            }
        }
        let (event_tx, _) = broadcast::channel(1024);
        Self {
            db,
            pty,
            auth,
            data_dir,
            prefix_dir,
            web_dir,
            target_pkg,
            daemon_url,
            saisoe_ctl_path,
            event_tx,
            secrets: Arc::new(RwLock::new(initial_secrets)),
            runs: SessionRuns::default(),
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            max_workers: Arc::new(RwLock::new(max_workers.max(1))),
            acp: saisoe_agents::AcpManager::new(),
            ota_last_check: Arc::new(RwLock::new(None)),
            ota_last_error: Arc::new(RwLock::new(None)),
            ota_downloaded_apk: Arc::new(RwLock::new(None)),
            nvidia_pool: Arc::new(crate::nvidia_proxy::KeyPool::default()),
            browser: Arc::new(crate::browser::BrowserHub::default()),
            nine_router_service: Arc::new(crate::nine_router_service::NineRouterService::new()),
            offline_service: Arc::new(crate::offline::OfflineService::new()),
        }
    }

    pub fn emit(&self, msg: WsBroadcast) {
        let _ = self.event_tx.send(msg);
    }

    pub async fn secrets_snapshot(&self) -> HashMap<String, String> {
        self.secrets.read().await.clone()
    }

    /// HOME for engine processes and their config files.
    pub fn home_dir(&self) -> PathBuf {
        let home_dir = self.prefix_dir.join("home");
        if home_dir.exists() {
            home_dir
        } else {
            std::env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| self.data_dir.clone())
        }
    }

    /// The saved 9router preset, if an address is configured.
    pub async fn nine_router_preset(
        &self,
    ) -> Result<Option<crate::nine_router::NineRouterPreset>, String> {
        crate::nine_router::preset_from_secrets(&self.secrets_snapshot().await)
    }

    /// The 9router preset as engines should use it: when the NVIDIA NIM
    /// backup is configured (keys + model) and the preset is active, engines
    /// are pointed at the daemon fallback proxy instead of 9router directly.
    pub async fn effective_nine_router_preset(
        &self,
    ) -> Result<Option<crate::nine_router::NineRouterPreset>, String> {
        let secrets = self.secrets_snapshot().await;
        // Offline GGUF preset wins while active: engines point at the
        // local llama-server through the daemon proxy (Anthropic/Gemini
        // translation included); the saved 9router preset is untouched
        // and comes back when offline is switched off.
        let mode = crate::offline::routing_mode(&secrets);
        let offline_model = secrets
            .get(crate::offline::KEY_OFFLINE_MODEL)
            .cloned()
            .unwrap_or_default();
        if mode == "offline" && !offline_model.is_empty() {
            let proxy = format!("{}/proxy", self.daemon_url.trim_end_matches('/'));
            return Ok(Some(crate::nine_router::NineRouterPreset {
                root: format!("http://127.0.0.1:{}", crate::offline::OFFLINE_PORT),
                api_key: "offline".into(),
                model: offline_model,
                proxy_root: Some(proxy.clone()),
                agy_proxy_root: Some(proxy),
            }));
        }
        let mut preset = crate::nine_router::preset_from_secrets(&secrets)?;
        if let Some(p) = preset.as_mut() {
            if p.is_active() {
                let proxy = format!("{}/proxy", self.daemon_url.trim_end_matches('/'));
                // AGY always uses the proxy too: its ACP server only knows
                // built-in Gemini labels, the proxy rewrites them to the
                // preset combo (see nine_router::agy_proxy_root).
                p.agy_proxy_root = Some(proxy.clone());
                if crate::nvidia_proxy::nvidia_from_secrets(&secrets).is_some_and(|n| n.is_active())
                    || mode.starts_with("combo")
                {
                    // Combo routing lives in the daemon proxy: engines
                    // always talk to the proxy, which tries 9router and
                    // the offline GGUF server in the chosen order.
                    p.proxy_root = Some(proxy);
                }
            }
        }
        Ok(preset)
    }

    /// Saved settings for a turn: all of them when the daemon calls the provider itself,
    /// otherwise only what the engine's process may see.
    pub async fn secrets_for_turn(&self, kind: &AgentKind) -> HashMap<String, String> {
        let mut secrets = self.secrets_snapshot().await;
        if *kind != AgentKind::DirectLlm {
            let keys = engine_secret_keys(kind);
            secrets.retain(|k, _| keys.contains(&k.as_str()));
        } else {
            // Connector tokens belong in session env, not provider calls.
            secrets.remove(crate::connectors::KEY_GITHUB_TOKEN);
            secrets.remove(crate::connectors::KEY_CLOUDFLARE_TOKEN);
            if let Some(keys) = secrets.get_mut(crate::nvidia_proxy::KEY_NVIDIA_API_KEYS) {
                // Direct API only needs to know the NVIDIA backup is configured
                // so it can route through the daemon proxy; the keys themselves
                // never leave the proxy.
                if !keys.trim().is_empty() {
                    *keys = "configured".to_string();
                }
            }
        }
        secrets
    }

    pub async fn secrets_status(&self) -> Value {
        let guard = self.secrets.read().await;
        let mut map = serde_json::Map::new();
        for key in KNOWN_SECRET_KEYS {
            let val = guard.get(*key).map(String::as_str).unwrap_or("");
            let configured = !val.is_empty();
            let hint = if !configured
                || *key == crate::nvidia_proxy::KEY_NVIDIA_API_KEYS
                || key.starts_with("CONNECTOR_")
            {
                // Never hint any part of the NVIDIA key list.
                String::new()
            } else if val.len() <= 8 {
                "****".to_string()
            } else {
                format!("{}...{}", &val[..4], &val[val.len() - 4..])
            };
            map.insert(
                (*key).to_string(),
                json!({
                    "configured": configured,
                    "hint": hint
                }),
            );
        }
        Value::Object(map)
    }

    /// Environment for a child process, with only the saved settings named in
    /// `secret_keys`. When `kind` is an engine the 9router preset covers and
    /// the preset is active, its derived environment overrides the plain
    /// provider settings for that engine.
    pub async fn child_env(
        &self,
        session_id: Option<&str>,
        secret_keys: &[&str],
        kind: Option<&AgentKind>,
    ) -> Vec<(String, String)> {
        let mut env = Vec::new();
        let bin_dir = self.prefix_dir.join("bin");
        let home_str = self.home_dir().to_string_lossy().to_string();
        let home_path = PathBuf::from(&home_str);
        let local_bin = home_path.join(".local/bin");

        let existing_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let new_path = if bin_dir.exists() {
            format!(
                "{}:{}:{existing_path}",
                bin_dir.display(),
                local_bin.display()
            )
        } else {
            format!("{}:{existing_path}", local_bin.display())
        };
        env.push(("PATH".into(), new_path));
        env.push((
            "PREFIX".into(),
            self.prefix_dir.to_string_lossy().to_string(),
        ));
        let tmp_str = self.prefix_dir.join("tmp").to_string_lossy().to_string();
        env.push(("TMPDIR".into(), tmp_str.clone()));
        env.push(("CLAUDE_CODE_TMPDIR".into(), tmp_str.clone()));

        env.push(("HOME".into(), home_str));
        env.push((
            "XDG_CONFIG_HOME".into(),
            home_path.join(".config").to_string_lossy().to_string(),
        ));
        env.push((
            "XDG_DATA_HOME".into(),
            home_path.join(".local/share").to_string_lossy().to_string(),
        ));
        env.push((
            "XDG_STATE_HOME".into(),
            home_path.join(".local/state").to_string_lossy().to_string(),
        ));
        env.push((
            "XDG_CACHE_HOME".into(),
            home_path.join(".cache").to_string_lossy().to_string(),
        ));

        let lib_dir = self.prefix_dir.join("lib");
        if lib_dir.exists() {
            let ld_val = match std::env::var("LD_LIBRARY_PATH") {
                Ok(existing) if !existing.trim().is_empty() => {
                    format!("{}:{existing}", lib_dir.display())
                }
                _ => lib_dir.to_string_lossy().to_string(),
            };
            env.push(("LD_LIBRARY_PATH".into(), ld_val));
        }
        let shell_launcher = self.prefix_dir.join("bin/saisoe/bash");
        if shell_launcher.exists() {
            env.push(("SHELL".into(), shell_launcher.to_string_lossy().to_string()));
            env.push((
                "CLAUDE_CODE_SHELL".into(),
                shell_launcher.to_string_lossy().to_string(),
            ));
        }

        // Prefix node/npm/OpenSSL binaries have the Termux openssl.cnf
        // path compiled in (unreachable here); point OPENSSL_CONF at the
        // prefix config so node starts at all.
        for (k, v) in saisoe_box::openssl_env(&self.prefix_dir) {
            env.push((k, v));
        }
        // Prefix git has the Termux system gitconfig compiled in
        // (unreachable here); pin git config to prefix/home so any
        // git a child runs (engines, terminal, uv/pip, npm) works.
        for (k, v) in saisoe_box::git_env(&self.prefix_dir) {
            env.push((k, v));
        }
        let cert_file = self.prefix_dir.join("etc/tls/cert.pem");
        if cert_file.exists() {
            let cert_str = cert_file.to_string_lossy().to_string();
            env.push(("SSL_CERT_FILE".into(), cert_str.clone()));
            env.push(("NODE_EXTRA_CA_CERTS".into(), cert_str));
        }

        let open_url_bin = self.prefix_dir.join("bin/saisoe-open-url");
        let xdg_open = self.prefix_dir.join("bin/xdg-open");
        if open_url_bin.exists() {
            env.push(("BROWSER".into(), open_url_bin.to_string_lossy().to_string()));
        } else if xdg_open.exists() {
            env.push(("BROWSER".into(), xdg_open.to_string_lossy().to_string()));
        }

        env.push(("SAISOE_DAEMON_URL".into(), self.daemon_url.clone()));
        env.push((
            "SAISOE_TOKEN".into(),
            self.auth.agent_token(session_id.unwrap_or_default()),
        ));
        if let Some(sid) = session_id {
            env.push(("SAISOE_SESSION_ID".into(), sid.to_string()));
        }
        let secrets = self.secrets_snapshot().await;
        for (k, v) in secrets.iter() {
            if !v.is_empty() && secret_keys.contains(&k.as_str()) {
                env.push((k.clone(), v.clone()));
            }
        }
        // Connectors: GitHub/Cloudflare tokens as session env so git
        // https, GitHub API and wrangler work without re-typing.
        let connector_access_id = match kind {
            Some(AgentKind::ClaudeBridge) => Some("claude"),
            Some(AgentKind::CodexCli) => Some("codex"),
            Some(AgentKind::AgyCli) => Some("agy"),
            Some(AgentKind::OpenCodeAcp) => Some("opencode"),
            Some(AgentKind::PtyTerminal) | None => Some("terminal"),
            _ => None,
        };
        for (k, v) in crate::connectors::connector_env(&secrets, connector_access_id) {
            match env.iter_mut().find(|(ek, _)| *ek == k) {
                Some(slot) => slot.1 = v,
                None => env.push((k, v)),
            }
        }
        // MCP env/header values: engine configs reference them by name
        // (${NAME} / env_vars / {env:NAME}), so engine processes need the
        // real values in their environment. Only for engines with MCP sync.
        if kind.is_some_and(|k| {
            matches!(
                k,
                AgentKind::ClaudeBridge
                    | AgentKind::CodexCli
                    | AgentKind::OpenCodeAcp
                    | AgentKind::AgyCli
            )
        }) {
            for (k, v) in secrets.iter() {
                if v.is_empty() {
                    continue;
                }
                let name = k
                    .strip_prefix(crate::mcp_skills::ENV_SECRET_PREFIX)
                    .or_else(|| k.strip_prefix(crate::mcp_skills::HDR_SECRET_PREFIX))
                    .and_then(|rest| rest.split_once("__"))
                    .map(|(_, name)| name);
                if let Some(name) = name {
                    match env.iter_mut().find(|(ek, _)| ek == name) {
                        Some(slot) => slot.1 = v.clone(),
                        None => env.push((name.to_string(), v.clone())),
                    }
                }
            }
        }
        if let Some(kind) = kind {
            if let Ok(Some(preset)) = self.effective_nine_router_preset().await {
                for (k, v) in crate::nine_router::derived_env(kind, &preset) {
                    match env.iter_mut().find(|(ek, _)| *ek == k) {
                        Some(slot) => slot.1 = v,
                        None => env.push((k, v)),
                    }
                }
            }
        }
        env
    }

    pub fn cancel_session(&self, session_id: &str) -> bool {
        self.runs.cancel(session_id)
    }

    /// Stops agent terminals that resumed this session's conversation. Plain shells
    /// and dev servers opened from the session are left alone.
    pub fn close_agent_tuis(&self, session_id: &str) -> usize {
        self.runs
            .take_tuis(session_id)
            .iter()
            .filter(|id| {
                let alive = self.pty.info(id).is_ok_and(|info| info.alive);
                self.pty.kill(id).is_ok() && alive
            })
            .count()
    }

    pub fn active_turn_count(&self) -> usize {
        self.runs.active_count()
    }
}

pub const SETTING_PERMISSION_PROFILE: &str = "permission_profile";

pub fn normalize_permission_profile(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ask" => "ask",
        "full_auto" | "full-auto" | "full" => "full_auto",
        _ => "workspace",
    }
}

pub fn default_claude_mode_for_profile(profile: &str, session_auto_approve: bool) -> &'static str {
    if session_auto_approve {
        return "bypassPermissions";
    }
    match normalize_permission_profile(profile) {
        "ask" => "default",
        "full_auto" => "bypassPermissions",
        _ => "acceptEdits",
    }
}

pub fn default_codex_sandbox_for_profile(
    profile: &str,
    session_auto_approve: bool,
) -> &'static str {
    if session_auto_approve {
        return "danger-full-access";
    }
    match normalize_permission_profile(profile) {
        "ask" => "read-only",
        "full_auto" => "danger-full-access",
        _ => "workspace-write",
    }
}
