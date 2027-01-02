use crate::auth::agent_may_call;
use crate::claude_terminal;
use crate::orchestrator::{self, HandoffRequest, SpawnWorkerRequest};
use crate::state::{
    terminal_agent_kind, terminal_secret_keys, AppState, WsBroadcast, KNOWN_SECRET_KEYS,
};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Extension, Path as AxumPath, Query, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use saisoe_box::{
    install_wrangler, installed_wrangler_version, uninstall_wrangler, wrangler_ready, PkgManager,
    PRESETS, WRANGLER_DESCRIPTION,
};
use saisoe_core::{
    board, git, AgentKind, BridgeConfig, BridgeKind, Project, Session, SessionStatus, Worktree,
};
use saisoe_pty::PtyBroadcast;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
struct TokenQuery {
    token: Option<String>,
    project_id: Option<String>,
    limit: Option<usize>,
    pending_only: Option<bool>,
    file: Option<String>,
    path: Option<String>,
    q: Option<String>,
    since_seq: Option<i64>,
    messages_only: Option<bool>,
    max_tool_chars: Option<usize>,
}

/// Turns away agent tokens on every route the agent tools do not need. Handlers
/// themselves only accept the host token unless this check has let the agent through.
async fn limit_agent_tokens(
    State(state): State<AppState>,
    Query(q): Query<TokenQuery>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some(session_id) = state.auth.agent_session(req.headers(), q.token.as_deref()) {
        if !agent_may_call(req.method(), req.uri().path()) {
            return err_resp(StatusCode::FORBIDDEN, "not available to agents");
        }
        // Swap in the host token so handlers keep a single authorization check.
        let host = format!("Bearer {}", state.auth.token);
        let Ok(host) = header::HeaderValue::from_str(&host) else {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "invalid host token");
        };
        req.headers_mut().insert(header::AUTHORIZATION, host);
        req.extensions_mut().insert(AgentCaller(session_id));
    }
    next.run(req).await
}

/// Session whose agent sent the request.
#[derive(Clone)]
struct AgentCaller(String);

fn check_auth(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<(), Response> {
    if !state.auth.verify_host_and_origin(headers) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden host or origin" })),
        )
            .into_response());
    }
    if !state.auth.is_authorized(headers, query_token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response());
    }
    Ok(())
}

fn err_resp(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    (status, Json(json!({ "error": msg.to_string() }))).into_response()
}

pub fn build_router(state: AppState) -> Router {
    let index_file = state.web_dir.join("index.html");
    let static_service = ServeDir::new(&state.web_dir).fallback(ServeFile::new(index_file));

    Router::new()
        // Health & Auth
        .route("/api/health", get(health))
        .route("/api/auth/session", post(exchange_auth_cookie))
        .route("/api/info", get(get_info))
        .route("/api/system/shell-test", post(shell_test))
        // AGY browser diagnostics (bounded rotating log, see agy_diag)
        .route(
            "/api/diagnostics/agy",
            get(get_agy_diagnostics).delete(clear_agy_diagnostics),
        )
        .route(
            "/api/diagnostics/agy/saisoe-ctl",
            post(report_saisoe_ctl_diagnostics),
        )
        // Projects & Worktrees & Git
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/:id", delete(delete_project))
        .route(
            "/api/projects/:id/worktrees",
            get(list_worktrees).post(create_worktree),
        )
        .route("/api/projects/:id/board", get(list_board))
        .route(
            "/api/projects/:id/board/:doc",
            get(read_board).put(write_board),
        )
        .route("/api/worktrees/:id", delete(delete_worktree))
        .route("/api/worktrees/:id/files", get(list_files))
        .route("/api/worktrees/:id/file", get(read_file).put(write_file))
        .route("/api/worktrees/:id/status", get(git_status))
        .route("/api/worktrees/:id/diff", get(git_diff))
        .route("/api/worktrees/:id/commit", post(git_commit))
        .route("/api/worktrees/:id/merge", post(git_merge))
        .route("/api/worktrees/:id/stage", post(git_stage))
        .route("/api/worktrees/:id/unstage", post(git_unstage))
        .route("/api/worktrees/:id/discard", post(git_discard))
        .route("/api/worktrees/:id/branches", get(git_branches))
        .route("/api/worktrees/:id/checkout", post(git_checkout))
        .route("/api/worktrees/:id/pull", post(git_pull))
        .route("/api/worktrees/:id/push", post(git_push))
        .route("/api/worktrees/:id/draft-commit", post(git_draft_commit))
        .route(
            "/api/worktrees/:id/github/issues",
            get(github_issues_handler),
        )
        .route(
            "/api/worktrees/:id/github/pr",
            post(github_create_pr_handler),
        )
        // Attachments (screenshots/images for Power Composer)
        .route(
            "/api/attachments",
            post(upload_attachment_handler).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/api/attachments/:name", get(get_attachment_handler))
        // Embedded Live Preview & Design Mode proxy
        .route("/api/preview/servers", get(list_preview_servers_handler))
        .route("/api/preview/proxy/:port", any(preview_proxy_root_handler))
        .route("/api/preview/proxy/:port/", any(preview_proxy_root_handler))
        .route(
            "/api/preview/proxy/:port/*rest",
            any(preview_proxy_path_handler),
        )
        // Sessions & Multi-Agent Orchestration
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/wait", post(wait_sessions))
        .route("/api/sessions/:id", get(get_session).delete(delete_session))
        .route("/api/sessions/:id/read", post(mark_read))
        .route("/api/sessions/:id/events", get(list_events))
        .route("/api/sessions/:id/handoffs", get(list_handoffs))
        .route("/api/sessions/:id/turns", post(send_turn))
        .route("/api/sessions/:id/cancel", post(cancel_turn))
        .route("/api/sessions/:id/spawn-worker", post(spawn_worker_handler))
        // Multi-engine team
        .route(
            "/api/teams",
            get(list_teams_handler).post(create_team_handler),
        )
        .route("/api/teams/:id/stop", post(stop_team_handler))
        .route("/api/sessions/:id/handoff", post(handoff_handler))
        .route("/api/sessions/:id/message", post(agent_message_handler))
        .route("/api/sessions/:id/acp/options", get(get_acp_options))
        .route("/api/sessions/:id/acp/option", post(set_acp_option_handler))
        .route("/api/sessions/:id/model", post(set_session_model_handler))
        .route(
            "/api/sessions/:id/config",
            post(update_session_config_handler),
        )
        .route(
            "/api/sessions/:id/claude-config",
            get(get_claude_config_handler),
        )
        .route(
            "/api/sessions/:id/codex-config",
            get(get_codex_config_handler),
        )
        .route(
            "/api/sessions/:id/attach-tui",
            post(attach_session_tui_handler),
        )
        // Approvals
        .route("/api/approvals", get(list_approvals))
        .route("/api/approvals/:id/resolve", post(resolve_approval))
        // PTY
        .route("/api/pty", get(list_ptys).post(spawn_pty))
        .route("/api/pty/:id", delete(kill_pty))
        // Bridges
        .route("/api/bridges", get(list_bridges).post(upsert_bridge))
        .route("/api/bridges/:id", delete(delete_bridge))
        // Native CLI engines
        .route("/api/claude-native/status", get(get_claude_native_status))
        .route("/api/claude-native/install", post(install_claude_native))
        .route("/api/agy-native/status", get(get_agy_native_status))
        .route("/api/agy-native/install", post(install_agy_native))
        .route("/api/codex-native/status", get(get_codex_native_status))
        .route("/api/codex-native/install", post(install_codex_native))
        .route("/api/engines/status", get(get_engines_status))
        .route("/api/engines/:id/install", post(install_engine_handler))
        .route("/api/engines/:id/uninstall", post(uninstall_engine_handler))
        .route("/api/host/open-url", post(host_open_url))
        // Secrets & Settings
        .route("/api/secrets", get(get_secrets_status).post(update_secrets))
        .route(
            "/api/nine-router",
            get(get_nine_router).post(update_nine_router),
        )
        .route(
            "/api/nine-router/scan-models",
            post(scan_nine_router_models),
        )
        .route(
            "/api/nine-router/service",
            get(get_nine_router_service).post(update_nine_router_service),
        )
        .route(
            "/api/nine-router/service/install",
            post(install_nine_router_service),
        )
        .route(
            "/api/nine-router/service/start",
            post(start_nine_router_service),
        )
        .route(
            "/api/nine-router/service/stop",
            post(stop_nine_router_service),
        )
        .route(
            "/api/nine-router/service/restart",
            post(restart_nine_router_service),
        )
        .route(
            "/api/nine-router/service/password",
            post(nine_router_dashboard_password),
        )
        .route(
            "/api/nine-router/service/import",
            post(import_nine_router_data),
        )
        // Offline GGUF models (llama-server on 127.0.0.1)
        .route("/api/offline", get(get_offline_status))
        .route("/api/offline/download", post(offline_download))
        .route(
            "/api/offline/download/cancel",
            post(offline_download_cancel),
        )
        .route("/api/offline/import", post(offline_import))
        .route("/api/offline/delete", post(offline_delete))
        .route("/api/offline/start", post(offline_start))
        .route("/api/offline/context", post(offline_context))
        .route("/api/offline/stop", post(offline_stop))
        .route("/api/offline/use", post(offline_use))
        .route(
            "/api/nvidia-backup",
            get(get_nvidia_backup).post(update_nvidia_backup),
        )
        .route("/api/nvidia-backup/scan-models", post(scan_nvidia_models))
        // Connectors (GitHub / Cloudflare tokens, vault-backed)
        .route("/api/connectors", get(get_connectors))
        .route("/api/connectors/github", post(update_github_connector))
        .route("/api/connectors/github/test", post(test_github_connector))
        .route(
            "/api/connectors/cloudflare",
            post(update_cloudflare_connector),
        )
        .route(
            "/api/connectors/cloudflare/test",
            post(test_cloudflare_connector),
        )
        // Shared MCP servers + skills for every engine
        .route("/api/mcp", get(list_mcp).post(upsert_mcp))
        .route("/api/mcp/:id", delete(delete_mcp))
        .route("/api/mcp/:id/test", post(test_mcp))
        .route(
            "/api/skills",
            get(list_skills_handler)
                .post(install_skill_handler)
                .layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route("/api/skills/:name", delete(delete_skill_handler))
        .route("/api/skills/:name/toggle", post(toggle_skill_handler))
        .route(
            "/api/skills/restore-bundled",
            post(restore_bundled_skills_handler),
        )
        // Agent browser (Android WebView driven via saisoe-ctl MCP tools)
        .route("/api/browser/command", post(browser_command_handler))
        .route("/api/browser/next", get(browser_next_handler))
        .route("/api/browser/result", post(browser_result_handler))
        .route("/api/browser/status", get(browser_status_handler))
        .route("/api/browser/stop", post(browser_stop_handler))
        .route("/api/browser/visibility", post(browser_visibility_handler))
        // 9router -> NVIDIA NIM fallback proxy for engines
        .route(
            "/proxy/v1/messages",
            post(crate::nvidia_proxy::proxy_messages),
        )
        .route(
            "/proxy/v1/chat/completions",
            post(crate::nvidia_proxy::proxy_chat_completions),
        )
        .route(
            "/proxy/v1/responses",
            post(crate::nvidia_proxy::proxy_responses),
        )
        .route("/proxy/v1/models", get(crate::nvidia_proxy::proxy_models))
        // Gemini-native front for AGY (model label rewritten to the combo)
        .route(
            "/proxy/v1beta/models",
            get(crate::nvidia_proxy::proxy_gemini_models),
        )
        .route(
            "/proxy/v1beta/*rest",
            post(crate::nvidia_proxy::proxy_gemini),
        )
        .route("/api/settings", get(get_settings).post(update_settings))
        // Hybrid OTA updates
        .route("/api/ota/status", get(get_ota_status))
        .route("/api/ota/config", post(update_ota_config))
        .route("/api/ota/check", post(check_ota_updates))
        .route("/api/ota/apply-web", post(apply_ota_web))
        .route("/api/ota/rollback-web", post(rollback_ota_web))
        .route("/api/ota/download-apk", post(download_ota_apk))
        // Package manager (saisoe-box)
        .route("/api/pkg/catalog", get(pkg_catalog))
        .route("/api/pkg/search", get(pkg_search))
        .route("/api/pkg/update", post(pkg_update))
        .route("/api/pkg/install", post(pkg_install))
        .route("/api/pkg/uninstall", post(pkg_uninstall))
        // WebSockets
        .route("/ws/events", get(ws_events))
        .route("/ws/pty/:id", get(ws_pty))
        // Static Web UI fallback
        .fallback_service(static_service)
        .layer(middleware::map_response(no_cache_html))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            limit_agent_tokens,
        ))
        .with_state(state)
}

async fn no_cache_html(mut resp: Response) -> Response {
    let is_html = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| ct.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false);
    if is_html {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-cache, no-store, must-revalidate"),
        );
    }
    resp
}

async fn health() -> impl IntoResponse {
    Json(json!({ "ok": true, "service": "saisoe-daemon" }))
}

#[derive(Deserialize)]
struct AuthExchangeBody {
    token: String,
}

async fn exchange_auth_cookie(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AuthExchangeBody>,
) -> Response {
    if !state.auth.verify_host_and_origin(&headers) {
        return err_resp(StatusCode::FORBIDDEN, "forbidden host or origin");
    }
    if !state.auth.verify_token(&body.token) {
        return err_resp(StatusCode::UNAUTHORIZED, "invalid token");
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    if let Ok(hv) = state.auth.cookie_header().parse() {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

async fn get_info(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let max_workers = *state.max_workers.read().await;
    let pkg_id = state.target_pkg.as_str();
    let (web_version, _) = crate::ota::current_web_version(&state.web_dir);
    let default_project_base = if state.prefix_dir.join("home").exists() {
        state.prefix_dir.join("home")
    } else {
        state.data_dir.join("projects")
    };
    Json(json!({
        "name": "SaIsoE Code",
        "version": env!("CARGO_PKG_VERSION"),
        "version_code": crate::ota::CURRENT_VERSION_CODE,
        "web_version": web_version,
        "pkg_id": pkg_id,
        "data_dir": state.data_dir,
        "prefix_dir": state.prefix_dir,
        "default_project_base": default_project_base,
        "sh_available": state.prefix_dir.join("bin/sh").exists(),
        "dash_installed": state.prefix_dir.join("bin/dash").exists(),
        "git_available": git::git_available(),
        "saisoe_ctl_available": state.saisoe_ctl_path.is_some(),
        "opencode_available": state.prefix_dir.join("bin/opencode").exists() || which("opencode"),
        "ssh_available": state.prefix_dir.join("bin/ssh").exists() || which("ssh"),
        "claude_native": saisoe_box::inspect_native_claude_status(&state.prefix_dir),
        "agy_native": saisoe_box::inspect_native_agy_status(&state.prefix_dir),
        "codex_native": saisoe_box::inspect_native_codex_status(&state.prefix_dir),
        "engines": saisoe_box::inspect_all_native_engines(&state.prefix_dir),
        "max_workers": max_workers,
        "secrets": state.secrets_status().await,
    }))
    .into_response()
}

/// Diagnostic: run `$PREFIX/bin/bash -lc 'echo ok; uname -a; dirname /a/b;
/// echo LD_LIBRARY_PATH=...'` exactly the way engines spawn it — direct
/// path, clean environment (no `PREFIX`, no `LD_LIBRARY_PATH`), PATH
/// pointing at the prefix so `uname`/`dirname` resolve to prefix binaries
/// that only load if the shim restored `LD_LIBRARY_PATH`. The shim has to
/// do all the work itself, including resolving the prefix from `$0` with
/// shell builtins only. Lets the user verify the shell from Settings
/// without starting an engine session.
async fn shell_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    // Heal first, in case packages changed since daemon start.
    let _ = saisoe_box::ensure_bash_shim(&state.prefix_dir);
    let (shim, real) = saisoe_box::bash_shim_status(&state.prefix_dir);
    let bash = state.prefix_dir.join("bin/bash");
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio::process::Command::new(&bash)
            .args([
                "-lc",
                "echo ok; uname -a; dirname /a/b; echo \"LD_LIBRARY_PATH=$LD_LIBRARY_PATH\"",
            ])
            .env_clear()
            .env(
                "PATH",
                format!("{}/bin:/system/bin", state.prefix_dir.display()),
            )
            .env("HOME", state.prefix_dir.join("home"))
            .output(),
    )
    .await;
    let (ok, exit_code, stdout, stderr) = match run {
        Ok(Ok(out)) => (
            out.status.success()
                && String::from_utf8_lossy(&out.stdout).contains("ok")
                && String::from_utf8_lossy(&out.stdout).contains("/a\n")
                && String::from_utf8_lossy(&out.stdout)
                    .contains(&format!("{}/lib", state.prefix_dir.display())),
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ),
        Ok(Err(e)) => (false, None, String::new(), format!("spawn failed: {e}")),
        Err(_) => (
            false,
            None,
            String::new(),
            "timed out after 10s".to_string(),
        ),
    };
    Json(json!({
        "ok": ok,
        "daemon_version": env!("CARGO_PKG_VERSION"),
        "bash_path": bash,
        "bash_is_shim": shim,
        "bash_real_present": real,
        "exit_code": exit_code,
        "stdout": stdout,
        "stderr": stderr,
    }))
    .into_response()
}

/// AGY browser diagnostics log (Settings -> System -> Diagnostics).
/// Host token only: agent tokens are turned away by
/// `limit_agent_tokens` before reaching here.
async fn get_agy_diagnostics(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(state.agy_diag.snapshot()).into_response()
}

async fn clear_agy_diagnostics(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    state.agy_diag.clear();
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct SaisoeCtlDiagnosticsBody {
    #[serde(default)]
    token_present: bool,
    #[serde(default)]
    session_id_present: bool,
    #[serde(default)]
    daemon_url_present: bool,
    #[serde(default)]
    engine: Option<String>,
}

/// saisoe-ctl startup report: presence booleans only, never values.
///
/// This endpoint deliberately also accepts reports it cannot
/// authenticate: when SAISOE_TOKEN did not reach saisoe-ctl, the
/// report of that fact cannot carry the token. The body can only
/// assert three booleans and an allowlisted engine label, entries
/// are marked verified/unverified, unverified reports are
/// throttled, and the log ring is bounded — so the worst a local
/// forger can do is add a clearly-marked unverified log line.
/// Host/origin is still checked (DNS-rebinding defence), and a
/// recognised agent/host token makes the report verified.
async fn report_saisoe_ctl_diagnostics(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    if !state.auth.verify_host_and_origin(&headers) {
        return err_resp(StatusCode::FORBIDDEN, "forbidden host or origin");
    }
    // AgentCaller is inserted by limit_agent_tokens only after the
    // agent token checked out; a host token verifies directly.
    let verified =
        req.extensions().get::<AgentCaller>().is_some() || state.auth.is_authorized(&headers, None);
    // Unverified reports are a loopback-only concession: if the
    // daemon is ever bound beyond loopback, they stop being
    // accepted at all.
    let loopback_bind = matches!(
        state.auth.bind_host.as_str(),
        "127.0.0.1" | "localhost" | "::1"
    );
    if !verified && !loopback_bind {
        return err_resp(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let bytes = match axum::body::to_bytes(req.into_body(), 4096).await {
        Ok(b) => b,
        Err(_) => return err_resp(StatusCode::BAD_REQUEST, "body too large"),
    };
    let body: SaisoeCtlDiagnosticsBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(_) => return err_resp(StatusCode::BAD_REQUEST, "invalid diagnostics body"),
    };
    let recorded = state.agy_diag.record_ctl_start(
        body.token_present,
        body.session_id_present,
        body.daemon_url_present,
        body.engine.as_deref(),
        verified,
    );
    Json(json!({ "ok": true, "recorded": recorded, "verified": verified })).into_response()
}

fn which(bin: &str) -> bool {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            if PathBuf::from(dir).join(bin).exists() {
                return true;
            }
        }
    }
    false
}

// ---- Projects ----

async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.list_projects().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct CreateProjectBody {
    name: String,
    root_path: String,
    #[serde(default)]
    init_git: bool,
}

async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<CreateProjectBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let root = PathBuf::from(body.root_path.trim());
    if !root.exists() {
        if let Err(e) = std::fs::create_dir_all(&root) {
            return err_resp(StatusCode::BAD_REQUEST, format!("cannot create dir: {e}"));
        }
    }
    let mut is_git = git::is_git_repo(&root);
    if body.init_git && !is_git {
        if git::init_repo(&root).is_ok() {
            is_git = true;
        }
    }
    let default_branch = if is_git {
        git::current_branch(&root).unwrap_or_else(|_| "main".into())
    } else {
        "main".into()
    };
    let _ = board::ensure_board_dir(&root);

    let now = Utc::now();
    let project = Project {
        id: Uuid::new_v4().to_string(),
        name: if body.name.trim().is_empty() {
            root.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Project")
                .to_string()
        } else {
            body.name.trim().to_string()
        },
        root_path: root.to_string_lossy().to_string(),
        is_git,
        default_branch: default_branch.clone(),
        created_at: now,
    };
    let project = match state.db.insert_project(project).await {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let main_wt = Worktree {
        id: Uuid::new_v4().to_string(),
        project_id: project.id.clone(),
        name: "main".into(),
        path: project.root_path.clone(),
        branch: default_branch,
        is_main: true,
        created_at: now,
    };
    let _ = state.db.insert_worktree(main_wt.clone()).await;

    (
        StatusCode::CREATED,
        Json(json!({ "project": project, "worktree": main_wt })),
    )
        .into_response()
}

async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.delete_project(id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- Worktrees & Git ----

async fn list_worktrees(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(project_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.list_worktrees(Some(project_id)).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct CreateWorktreeBody {
    name: String,
    branch: String,
    base_ref: Option<String>,
}

async fn create_worktree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(project_id): AxumPath<String>,
    Json(body): Json<CreateWorktreeBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let project = match state.db.get_project(project_id.clone()).await {
        Ok(Some(p)) => p,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "project not found"),
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let wt_path = state
        .data_dir
        .join("worktrees")
        .join(&project_id)
        .join(&body.name);
    if let Err(e) = git::create_worktree(
        std::path::Path::new(&project.root_path),
        &wt_path,
        &body.branch,
        body.base_ref.as_deref(),
    ) {
        return err_resp(StatusCode::BAD_REQUEST, e);
    }
    let wt = Worktree {
        id: Uuid::new_v4().to_string(),
        project_id,
        name: body.name,
        path: wt_path.to_string_lossy().to_string(),
        branch: body.branch,
        is_main: false,
        created_at: Utc::now(),
    };
    match state.db.insert_worktree(wt).await {
        Ok(w) => (StatusCode::CREATED, Json(w)).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn delete_worktree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if let Ok(Some(wt)) = state.db.get_worktree(id.clone()).await {
        if !wt.is_main {
            if let Ok(Some(proj)) = state.db.get_project(wt.project_id).await {
                let _ = git::remove_worktree(
                    std::path::Path::new(&proj.root_path),
                    std::path::Path::new(&wt.path),
                    true,
                );
            }
        }
    }
    match state.db.delete_worktree(id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn list_files(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::list_files_tree(std::path::Path::new(&wt.path), 5) {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn read_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let rel = q.path.unwrap_or_default();
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let target = match git::safe_join(std::path::Path::new(&wt.path), &rel) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    match std::fs::read_to_string(&target) {
        Ok(content) => Json(json!({ "path": rel, "content": content })).into_response(),
        Err(e) => err_resp(StatusCode::NOT_FOUND, e),
    }
}

#[derive(Deserialize)]
struct WriteFileBody {
    path: String,
    content: String,
}

async fn write_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<WriteFileBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let target = match git::safe_join(std::path::Path::new(&wt.path), &body.path) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    if let Some(parent) = target.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&target, &body.content) {
        Ok(()) => Json(json!({ "ok": true, "path": body.path })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn git_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::status_files(std::path::Path::new(&wt.path)) {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn git_diff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::unified_diff(std::path::Path::new(&wt.path), q.file.as_deref()) {
        Ok(diff) => Json(json!({ "diff": diff })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct CommitBody {
    message: String,
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    staged_only: bool,
}

async fn git_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<CommitBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::commit_changes(
        std::path::Path::new(&wt.path),
        &body.message,
        body.files,
        body.staged_only,
    ) {
        Ok(out) => Json(json!({ "ok": true, "output": out })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct GitPathBody {
    path: String,
}

async fn git_stage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<GitPathBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::stage_file(std::path::Path::new(&wt.path), &body.path) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn git_unstage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<GitPathBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::unstage_file(std::path::Path::new(&wt.path), &body.path) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn git_discard(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<GitPathBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::discard_file(std::path::Path::new(&wt.path), &body.path) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn git_branches(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let wt_path = std::path::Path::new(&wt.path);
    let current = git::current_branch(wt_path).unwrap_or_else(|_| wt.branch.clone());
    match git::list_branches(wt_path) {
        Ok(branches) => Json(json!({ "current": current, "branches": branches })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct CheckoutBody {
    branch: String,
    #[serde(default)]
    create: bool,
}

async fn git_checkout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<CheckoutBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id.clone()).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let branch_trimmed = body.branch.trim().to_string();
    match git::checkout_branch(std::path::Path::new(&wt.path), &branch_trimmed, body.create) {
        Ok(out) => {
            let updated = state
                .db
                .update_worktree_branch(wt_id, branch_trimmed.clone())
                .await
                .ok()
                .flatten();
            Json(
                json!({ "ok": true, "branch": branch_trimmed, "worktree": updated, "output": out }),
            )
            .into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn git_pull(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match git::pull_branch(std::path::Path::new(&wt.path)) {
        Ok(out) => Json(json!({ "ok": true, "output": out })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize, Default)]
struct PushBody {
    #[serde(default)]
    set_upstream: bool,
}

async fn git_push(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    body: Option<Json<PushBody>>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let set_upstream = body.map(|b| b.set_upstream).unwrap_or(false);
    match git::push_branch(std::path::Path::new(&wt.path), set_upstream) {
        Ok(out) => Json(json!({ "ok": true, "output": out })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn git_draft_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    match crate::github::draft_commit_message(std::path::Path::new(&wt.path)) {
        Ok(message) => Json(json!({ "message": message })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn github_issues_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let env = state.child_env(None, &[], None).await;
    let val =
        crate::github::list_github_issues(std::path::Path::new(&wt.path), &state.prefix_dir, &env)
            .await;
    Json(val).into_response()
}

#[derive(Deserialize)]
struct CreatePrBody {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    draft: bool,
}

async fn github_create_pr_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
    Json(body): Json<CreatePrBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    let env = state.child_env(None, &[], None).await;
    match crate::github::create_github_pr(
        std::path::Path::new(&wt.path),
        &state.prefix_dir,
        &env,
        &body.title,
        &body.body,
        body.base.as_deref(),
        body.draft,
    )
    .await
    {
        Ok(val) => Json(val).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

// ---- Image Attachments ----

const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

#[derive(Deserialize)]
struct UploadAttachmentBody {
    filename: String,
    mime_type: String,
    data_base64: String,
}

fn allowed_image_ext(filename: &str, mime: &str) -> Option<(&'static str, &'static str)> {
    let low_mime = mime.trim().to_ascii_lowercase();
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match (low_mime.as_str(), ext.as_str()) {
        ("image/png", _) | (_, "png") => Some(("png", "image/png")),
        ("image/jpeg", _) | ("image/jpg", _) | (_, "jpg") | (_, "jpeg") => {
            Some(("jpg", "image/jpeg"))
        }
        ("image/webp", _) | (_, "webp") => Some(("webp", "image/webp")),
        ("image/gif", _) | (_, "gif") => Some(("gif", "image/gif")),
        _ => None,
    }
}

fn decode_base64_std(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\n' | b'\r' | b'\t'))
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return Err("invalid base64 length".into());
    }
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0]).ok_or_else(|| "invalid base64 char".to_string())?;
        let b = val(chunk[1]).ok_or_else(|| "invalid base64 char".to_string())?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';
        let c = if pad_c {
            0
        } else {
            val(chunk[2]).ok_or_else(|| "invalid base64 char".to_string())?
        };
        let d = if pad_d {
            0
        } else {
            val(chunk[3]).ok_or_else(|| "invalid base64 char".to_string())?
        };
        out.push((a << 2) | (b >> 4));
        if !pad_c {
            out.push((b << 4) | (c >> 2));
        }
        if !pad_d {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn is_safe_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

async fn upload_attachment_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UploadAttachmentBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some((ext, canonical_mime)) = allowed_image_ext(&body.filename, &body.mime_type) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "only png, jpg, webp, and gif image attachments are supported",
        );
    };
    let raw_b64 = body
        .data_base64
        .split_once(",")
        .map(|(_, rest)| rest)
        .unwrap_or(&body.data_base64);
    let bytes = match decode_base64_std(raw_b64) {
        Ok(b) => b,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("invalid image data: {e}")),
    };
    if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
        return err_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            "attachment must be between 1 byte and 10 MiB",
        );
    }

    let dir = state.data_dir.join("attachments");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let id = Uuid::new_v4().to_string();
    let file_name = format!("{id}.{ext}");
    let target = dir.join(&file_name);
    if let Err(e) = std::fs::write(&target, &bytes) {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "file_name": file_name,
            "path": target.to_string_lossy(),
            "url": format!("/api/attachments/{file_name}"),
            "mime_type": canonical_mime,
            "size": bytes.len(),
        })),
    )
        .into_response()
}

async fn get_attachment_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if !is_safe_attachment_name(&name) {
        return err_resp(StatusCode::BAD_REQUEST, "invalid attachment filename");
    }
    let Some((_, mime)) = allowed_image_ext(&name, "") else {
        return err_resp(StatusCode::BAD_REQUEST, "unsupported attachment type");
    };
    let target = state.data_dir.join("attachments").join(&name);
    let Ok(bytes) = std::fs::read(&target) else {
        return err_resp(StatusCode::NOT_FOUND, "attachment not found");
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "private, max-age=3600")
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| err_resp(StatusCode::INTERNAL_SERVER_ERROR, "response build error"))
}

// ---- Embedded Live Preview & Design Mode Proxy ----

async fn list_preview_servers_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let daemon_port = crate::preview::parse_daemon_port(&state.daemon_url);
    let mut snaps = Vec::new();
    for info in state.pty.list() {
        if let Ok(raw) = state.pty.snapshot(&info.id) {
            let tail_start = raw.len().saturating_sub(8192);
            let txt = String::from_utf8_lossy(&raw[tail_start..]).to_string();
            snaps.push((info.id, txt));
        }
    }
    Json(crate::preview::discover_local_servers(daemon_port, &snaps)).into_response()
}

async fn preview_proxy_root_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(port): AxumPath<u16>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let daemon_port = crate::preview::parse_daemon_port(&state.daemon_url);
    crate::preview::proxy_preview_request(
        port,
        daemon_port,
        "",
        uri.query(),
        method,
        &headers,
        body,
    )
    .await
}

async fn preview_proxy_path_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath((port, rest)): AxumPath<(u16, String)>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let daemon_port = crate::preview::parse_daemon_port(&state.daemon_url);
    crate::preview::proxy_preview_request(
        port,
        daemon_port,
        &rest,
        uri.query(),
        method,
        &headers,
        body,
    )
    .await
}

async fn git_merge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(wt_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(wt) = state.db.get_worktree(wt_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "worktree not found");
    };
    if wt.is_main {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "cannot merge main worktree into itself",
        );
    }
    let Some(proj) = state.db.get_project(wt.project_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "project not found");
    };
    match git::merge_branch(std::path::Path::new(&proj.root_path), &wt.branch) {
        Ok(out) => Json(json!({ "ok": true, "output": out })).into_response(),
        Err(e) => err_resp(StatusCode::CONFLICT, e),
    }
}

// ---- Board ----

async fn list_board(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(project_id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(proj) = state.db.get_project(project_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "project not found");
    };
    match board::list_board_docs(std::path::Path::new(&proj.root_path)) {
        Ok(docs) => Json(docs).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn read_board(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath((project_id, doc)): AxumPath<(String, String)>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(proj) = state.db.get_project(project_id).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "project not found");
    };
    match board::read_board_doc(std::path::Path::new(&proj.root_path), &doc) {
        Ok(d) => Json(d).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct WriteBoardBody {
    content: String,
    #[serde(default)]
    append: bool,
    #[serde(default)]
    author: Option<String>,
}

async fn write_board(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath((project_id, doc)): AxumPath<(String, String)>,
    Json(body): Json<WriteBoardBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(proj) = state
        .db
        .get_project(project_id.clone())
        .await
        .ok()
        .flatten()
    else {
        return err_resp(StatusCode::NOT_FOUND, "project not found");
    };
    let root = std::path::Path::new(&proj.root_path);
    let res = if body.append {
        board::append_board_entry(
            root,
            &doc,
            body.author.as_deref().unwrap_or("User"),
            &body.content,
        )
    } else {
        board::write_board_doc(root, &doc, &body.content)
    };
    match res {
        Ok(d) => {
            state.emit(WsBroadcast::BoardUpdated { project_id, doc });
            Json(d).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

// ---- Sessions & Orchestration ----

async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.list_sessions(q.project_id).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct CreateSessionBody {
    project_id: String,
    #[serde(default)]
    worktree_id: Option<String>,
    #[serde(default)]
    parent_session_id: Option<String>,
    title: String,
    agent_kind: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    auto_approve: Option<bool>,
}

async fn create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<CreateSessionBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let worktree_id = match body.worktree_id {
        Some(w) if !w.is_empty() => w,
        _ => match state.db.list_worktrees(Some(body.project_id.clone())).await {
            Ok(list) if !list.is_empty() => list[0].id.clone(),
            _ => return err_resp(StatusCode::BAD_REQUEST, "no worktree found for project"),
        },
    };
    let kind = AgentKind::parse(&body.agent_kind);
    if kind.is_removed() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "that engine was removed from SaIsoE Code; choose Claude Code, Codex, AGY, or OpenCode",
        );
    }
    let profile = state
        .db
        .get_setting(crate::state::SETTING_PERMISSION_PROFILE.into())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let auto_approve = body
        .auto_approve
        .unwrap_or_else(|| crate::state::normalize_permission_profile(&profile) == "full_auto");
    let now = Utc::now();
    let session = Session {
        id: Uuid::new_v4().to_string(),
        project_id: body.project_id,
        worktree_id,
        parent_session_id: body.parent_session_id,
        handoff_from_session_id: None,
        title: if body.title.trim().is_empty() {
            kind.display_name().to_string()
        } else {
            body.title.trim().to_string()
        },
        agent_kind: kind.clone(),
        provider: if body.provider.trim().is_empty() {
            kind.default_provider().to_string()
        } else {
            body.provider
        },
        model: body.model,
        command: body
            .command
            .filter(|s| !s.trim().is_empty())
            .or_else(|| kind.default_command().map(String::from)),
        status: SessionStatus::Idle,
        unread: false,
        auto_approve,
        pty_id: None,
        created_at: now,
        updated_at: now,
    };
    let session = match state.db.insert_session(session).await {
        Ok(s) => s,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    state.emit(WsBroadcast::SessionUpdated {
        session: session.clone(),
    });
    let is_native_claude = orchestrator::is_native_claude_session(&state, &session).await;
    if matches!(session.agent_kind, AgentKind::PtyTerminal)
        || (session.agent_kind == AgentKind::ClaudeBridge && !is_native_claude)
    {
        if let Ok(Some(wt)) = state.db.get_worktree(session.worktree_id.clone()).await {
            let _ = orchestrator::ensure_session_pty(&state, &session, &wt).await;
        }
    }
    let fresh = state
        .db
        .get_session(session.id.clone())
        .await
        .ok()
        .flatten()
        .unwrap_or(session);
    (StatusCode::CREATED, Json(fresh)).into_response()
}

async fn get_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.get_session(id).await {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "session not found"),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn delete_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    state.cancel_session(&id);
    state.close_agent_tuis(&id);
    state.auth.revoke_agent_token(&id);
    state.acp.close_session(&id).await;
    if let Ok(Some(s)) = state.db.get_session(id.clone()).await {
        if let Some(pid) = s.pty_id {
            let _ = state.pty.kill(&pid);
        }
    }
    claude_terminal::forget(&state, &id).await;
    match state.db.delete_session(id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn mark_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let _ = state.db.mark_session_read(id.clone()).await;
    if let Ok(Some(s)) = state.db.get_session(id).await {
        state.emit(WsBroadcast::SessionUpdated { session: s.clone() });
        return Json(s).into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

async fn list_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let res = if let Some(since_seq) = q.since_seq {
        state.db.list_events_since(id, since_seq, limit).await
    } else if q.messages_only.is_some() || q.max_tool_chars.is_some() {
        orchestrator::read_session_for_agent(
            &state,
            &id,
            limit,
            q.messages_only.unwrap_or(false),
            q.max_tool_chars.unwrap_or(usize::MAX),
        )
        .await
    } else {
        state.db.list_events(id, limit).await
    };
    match res {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn list_handoffs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.list_handoffs(id).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct TurnBody {
    prompt: String,
    /// Another session of the project whose context goes along with the prompt.
    #[serde(default)]
    context_from: Option<String>,
}

async fn send_turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<TurnBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let started = match body.context_from.filter(|s| !s.trim().is_empty()) {
        Some(source) => orchestrator::start_turn_with_context(state, id, body.prompt, source).await,
        None => orchestrator::start_turn(state, id, body.prompt, true).await,
    };
    match started {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn cancel_turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let cancelled = state.cancel_session(&id);
    Json(json!({ "ok": true, "cancelled": cancelled })).into_response()
}

// ---- Multi-engine team ----

#[derive(Deserialize, Default)]
struct ListTeamsQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn list_teams_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListTeamsQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match crate::team::list_teams(&state, q.project_id.as_deref()).await {
        Ok(teams) => Json(teams).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn create_team_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<crate::team::CreateTeamRequest>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match crate::team::create_team(&state, body).await {
        Ok(team) => (StatusCode::CREATED, Json(team)).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn stop_team_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match crate::team::stop_team(&state, &id).await {
        Ok(team) => Json(team).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn spawn_worker_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(parent_id): AxumPath<String>,
    caller: Option<Extension<AgentCaller>>,
    Json(mut body): Json<SpawnWorkerRequest>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if let Some(Extension(AgentCaller(id))) = caller {
        body.auto_approve = orchestrator::clamp_auto_approve(&state, &id, body.auto_approve).await;
    }
    match orchestrator::spawn_worker(&state, &parent_id, body).await {
        Ok(worker) => (StatusCode::CREATED, Json(worker)).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn handoff_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(source_id): AxumPath<String>,
    caller: Option<Extension<AgentCaller>>,
    Json(mut body): Json<HandoffRequest>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if let Some(Extension(AgentCaller(id))) = caller {
        body.auto_approve = orchestrator::clamp_auto_approve(&state, &id, body.auto_approve).await;
    }
    match orchestrator::handoff_session(&state, &source_id, body).await {
        Ok((handoff, target_session)) => (
            StatusCode::CREATED,
            Json(json!({ "handoff": handoff, "target_session": target_session })),
        )
            .into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct AgentMessageBody {
    from_session_id: Option<String>,
    content: String,
    #[serde(default = "default_true")]
    trigger_turn: bool,
}

fn default_true() -> bool {
    true
}

async fn agent_message_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(to_id): AxumPath<String>,
    Json(body): Json<AgentMessageBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match orchestrator::send_inter_agent_message(
        &state,
        body.from_session_id,
        &to_id,
        &body.content,
        body.trigger_turn,
    )
    .await
    {
        Ok(msg) => (StatusCode::CREATED, Json(msg)).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct WaitBody {
    session_ids: Vec<String>,
    #[serde(default = "default_wait_timeout")]
    timeout_secs: u64,
}

fn default_wait_timeout() -> u64 {
    120
}

async fn wait_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<WaitBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match orchestrator::wait_for_sessions(&state, &body.session_ids, body.timeout_secs).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- Approvals ----

async fn list_approvals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state
        .db
        .list_approvals(q.pending_only.unwrap_or(true))
        .await
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct ResolveApprovalBody {
    approved: bool,
    #[serde(default)]
    reason: Option<String>,
}

async fn resolve_approval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<ResolveApprovalBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match orchestrator::resolve_pending_approval(&state, &id, body.approved, body.reason).await {
        Ok(item) => Json(item).into_response(),
        Err(e) => err_resp(StatusCode::NOT_FOUND, e),
    }
}

async fn get_acp_options(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match orchestrator::probe_acp_options(&state, &id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct SetAcpOptionBody {
    config_id: String,
    value: String,
}

async fn set_acp_option_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<SetAcpOptionBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match orchestrator::set_acp_option(&state, &id, &body.config_id, &body.value).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct SetSessionModelBody {
    model: String,
    #[serde(default)]
    provider: Option<String>,
}

async fn set_session_model_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<SetSessionModelBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if let Err(e) = state
        .db
        .update_session_model(id.clone(), body.provider, body.model)
        .await
    {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    match state.db.get_session(id).await {
        Ok(Some(s)) => {
            state.emit(WsBroadcast::SessionUpdated { session: s.clone() });
            Json(s).into_response()
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "session not found"),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct UpdateSessionConfigBody {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    auto_approve: Option<bool>,
    #[serde(default)]
    claude_mode: Option<String>,
    #[serde(default)]
    codex_sandbox: Option<String>,
    #[serde(default)]
    codex_effort: Option<String>,
}

async fn update_session_config_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<UpdateSessionConfigBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(existing) = state.db.get_session(id.clone()).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "session not found");
    };
    if let Some(title) = body
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if let Err(e) = state.db.update_session_title(id.clone(), title).await {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if body.model.is_some() || body.provider.is_some() {
        let model = body.model.unwrap_or_else(|| existing.model.clone());
        if let Err(e) = state
            .db
            .update_session_model(id.clone(), body.provider, model)
            .await
        {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Some(aa) = body.auto_approve {
        if let Err(e) = state.db.update_session_auto_approve(id.clone(), aa).await {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Some(mode) = body
        .claude_mode
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let allowed = [
            "acceptEdits",
            "auto",
            "plan",
            "bypassPermissions",
            "default",
        ];
        if !allowed.contains(&mode.as_str()) {
            return err_resp(StatusCode::BAD_REQUEST, "invalid claude_mode");
        }
        if let Err(e) = state
            .db
            .set_setting(format!("claude_mode:{id}"), mode)
            .await
        {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Some(sandbox) = body
        .codex_sandbox
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let allowed = ["danger-full-access", "workspace-write", "read-only"];
        if !allowed.contains(&sandbox.as_str()) {
            return err_resp(StatusCode::BAD_REQUEST, "invalid codex_sandbox");
        }
        if let Err(e) = state
            .db
            .set_setting(format!("codex_sandbox:{id}"), sandbox)
            .await
        {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Some(effort_raw) = body.codex_effort {
        let effort = effort_raw.trim().to_string();
        let allowed = ["", "low", "medium", "high", "xhigh"];
        if !allowed.contains(&effort.as_str()) {
            return err_resp(StatusCode::BAD_REQUEST, "invalid codex_effort");
        }
        if let Err(e) = state
            .db
            .set_setting(format!("codex_effort:{id}"), effort)
            .await
        {
            return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    match state.db.get_session(id).await {
        Ok(Some(s)) => {
            state.emit(WsBroadcast::SessionUpdated { session: s.clone() });
            Json(s).into_response()
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "session not found"),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn get_claude_config_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(sess) = state.db.get_session(id.clone()).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "session not found");
    };
    let stored_mode = match state
        .db
        .get_setting(format!("claude_mode:{id}"))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
    {
        Some(v) => v,
        None => {
            let profile = state
                .db
                .get_setting(crate::state::SETTING_PERMISSION_PROFILE.into())
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            crate::state::default_claude_mode_for_profile(&profile, sess.auto_approve).into()
        }
    };
    let claude_session_id = state
        .db
        .get_setting(format!("claude_sid:{id}"))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    Json(json!({
        "permission_mode": stored_mode,
        "claude_session_id": claude_session_id,
    }))
    .into_response()
}

async fn get_codex_config_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(sess) = state.db.get_session(id.clone()).await.ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "session not found");
    };
    let sandbox_mode = match state
        .db
        .get_setting(format!("codex_sandbox:{id}"))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
    {
        Some(v) => v,
        None => {
            let profile = state
                .db
                .get_setting(crate::state::SETTING_PERMISSION_PROFILE.into())
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            crate::state::default_codex_sandbox_for_profile(&profile, sess.auto_approve).into()
        }
    };
    let reasoning_effort = state
        .db
        .get_setting(format!("codex_effort:{id}"))
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let codex_session_id = state
        .db
        .get_setting(format!("codex_sid:{id}"))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    Json(json!({
        "sandbox_mode": sandbox_mode,
        "reasoning_effort": reasoning_effort,
        "codex_session_id": codex_session_id,
    }))
    .into_response()
}

// ---- PTY ----

async fn list_ptys(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(state.pty.list()).into_response()
}

#[derive(Deserialize)]
struct SpawnPtyBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default = "default_rows")]
    rows: u16,
    #[serde(default = "default_cols")]
    cols: u16,
}

fn default_rows() -> u16 {
    32
}
fn default_cols() -> u16 {
    100
}

async fn attach_session_tui_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match orchestrator::attach_session_tui(&state, &id).await {
        Ok((pty_id, reused)) => Json(json!({ "id": pty_id, "reused": reused })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn spawn_pty(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<SpawnPtyBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let id = body
        .id
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("pty-{}", &Uuid::new_v4().to_string()[..8]));

    let trimmed_cmd = body.command.as_deref().map(str::trim).unwrap_or("");
    let mut agent_tui_run = None;
    if let Some(sid) = body.session_id.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Ok(Some(sess)) = state.db.get_session(sid.to_string()).await {
            if body.args.is_empty()
                && orchestrator::session_tui_command(&sess.agent_kind) == Some(trimmed_cmd)
            {
                match state.runs.lock_for_terminal(sid).await {
                    Some(guard) => agent_tui_run = Some(guard),
                    None => {
                        return err_resp(StatusCode::CONFLICT, orchestrator::AGENT_BUSY_IN_CHAT)
                    }
                }
                state.close_agent_tuis(sid);
            }
        }
    }
    let (cmd, args) = if trimmed_cmd == "claude" && body.args.is_empty() {
        let resume_sid = match body.session_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sid) => state
                .db
                .get_setting(format!("claude_sid:{sid}"))
                .await
                .ok()
                .flatten()
                .filter(|s| !s.trim().is_empty()),
            None => None,
        };
        let (raw_bin, launch_args) = saisoe_agents::bridge::build_native_glibc_claude_launch(
            &state.prefix_dir,
            "claude",
            resume_sid.as_deref(),
        );
        let bin = if raw_bin == "sh" {
            orchestrator::default_shell(&state.prefix_dir)
        } else {
            saisoe_agents::acp::resolve_executable(&raw_bin, Some(&state.prefix_dir), &[])
                .to_string_lossy()
                .to_string()
        };
        (bin, launch_args)
    } else if trimmed_cmd == "opencode" && body.args.is_empty() {
        let resume_sid = match body.session_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sid) => {
                state.acp.close_session(sid).await;
                state
                    .db
                    .get_setting(format!("opencode_sid:{sid}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| {
                        let t = s.trim();
                        !t.is_empty() && t != "default"
                    })
            }
            None => None,
        };
        let (raw_bin, launch_args) = saisoe_agents::bridge::build_native_opencode_launch(
            &state.prefix_dir,
            resume_sid.as_deref(),
        );
        let bin = if raw_bin == "sh" {
            orchestrator::default_shell(&state.prefix_dir)
        } else {
            saisoe_agents::acp::resolve_executable(&raw_bin, Some(&state.prefix_dir), &[])
                .to_string_lossy()
                .to_string()
        };
        (bin, launch_args)
    } else if trimmed_cmd == "agy" && body.args.is_empty() {
        let resume_sid = match body.session_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sid) => {
                state.acp.close_session(sid).await;
                state
                    .db
                    .get_setting(format!("agy_sid:{sid}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| {
                        let t = s.trim();
                        !t.is_empty() && t != "default"
                    })
            }
            None => None,
        };
        let (raw_bin, launch_args) = saisoe_agents::bridge::build_native_agy_launch(
            &state.prefix_dir,
            resume_sid.as_deref(),
        );
        let bin = if raw_bin == "sh" {
            orchestrator::default_shell(&state.prefix_dir)
        } else {
            saisoe_agents::acp::resolve_executable(&raw_bin, Some(&state.prefix_dir), &[])
                .to_string_lossy()
                .to_string()
        };
        (bin, launch_args)
    } else if trimmed_cmd == "codex" && body.args.is_empty() {
        let resume_sid = match body.session_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sid) => state
                .db
                .get_setting(format!("codex_sid:{sid}"))
                .await
                .ok()
                .flatten()
                .filter(|s| {
                    let t = s.trim();
                    !t.is_empty() && t != "default"
                }),
            None => None,
        };
        let (raw_bin, launch_args) = saisoe_agents::bridge::build_native_codex_launch(
            &state.prefix_dir,
            resume_sid.as_deref(),
        );
        let bin = if raw_bin == "sh" {
            orchestrator::default_shell(&state.prefix_dir)
        } else {
            saisoe_agents::acp::resolve_executable(&raw_bin, Some(&state.prefix_dir), &[])
                .to_string_lossy()
                .to_string()
        };
        (bin, launch_args)
    } else if !trimmed_cmd.is_empty() {
        if body.args.is_empty() {
            let parts = saisoe_agents::acp::split_command(trimmed_cmd);
            if parts.is_empty() {
                (orchestrator::default_shell(&state.prefix_dir), vec![])
            } else {
                let resolved =
                    saisoe_agents::acp::resolve_executable(&parts[0], Some(&state.prefix_dir), &[]);
                (resolved.to_string_lossy().to_string(), parts[1..].to_vec())
            }
        } else {
            let resolved =
                saisoe_agents::acp::resolve_executable(trimmed_cmd, Some(&state.prefix_dir), &[]);
            (resolved.to_string_lossy().to_string(), body.args.clone())
        }
    } else {
        (
            orchestrator::default_shell(&state.prefix_dir),
            body.args.clone(),
        )
    };

    let cwd = if let Some(c) = body.cwd.filter(|s| !s.trim().is_empty()) {
        PathBuf::from(c)
    } else if let Some(sid) = body.session_id.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(Some(sess)) = state.db.get_session(sid.to_string()).await {
            if let Ok(Some(wt)) = state.db.get_worktree(sess.worktree_id).await {
                PathBuf::from(wt.path)
            } else {
                state.data_dir.clone()
            }
        } else {
            state.data_dir.clone()
        }
    } else if state.prefix_dir.join("home").exists() {
        state.prefix_dir.join("home")
    } else {
        state.data_dir.clone()
    };

    let term_kind = terminal_agent_kind(trimmed_cmd);
    let mut env = state
        .child_env(
            body.session_id.as_deref(),
            terminal_secret_keys(trimmed_cmd),
            term_kind.as_ref(),
        )
        .await;
    let followed_session = body
        .session_id
        .clone()
        .filter(|_| agent_tui_run.is_some() && trimmed_cmd == "claude");
    if let Some(sid) = &followed_session {
        env.extend(orchestrator::claude_terminal_env(&state, sid).await);
    }
    match state
        .pty
        .spawn(id, &cmd, &args, &cwd, &env, body.rows, body.cols)
    {
        Ok(info) => {
            if let Some(sid) = followed_session {
                claude_terminal::follow(state.clone(), sid, info.id.clone());
            }
            if let Some(sid) = body.session_id.filter(|s| !s.trim().is_empty()) {
                if agent_tui_run.is_some() {
                    state.runs.register_tui(&sid, &info.id);
                }
                let _ = state
                    .db
                    .update_session_pty(sid.clone(), Some(info.id.clone()))
                    .await;
                if let Ok(Some(updated)) = state.db.get_session(sid).await {
                    state.emit(WsBroadcast::SessionUpdated { session: updated });
                }
            }
            (StatusCode::CREATED, Json(info)).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn kill_pty(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.pty.kill(&id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::NOT_FOUND, e),
    }
}

// ---- Native CLI Engines ----

async fn get_claude_native_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(saisoe_box::inspect_native_claude_status(&state.prefix_dir)).into_response()
}

async fn install_claude_native(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let job_id = Uuid::new_v4().to_string();
    let job_id_c = job_id.clone();
    let state_c = state.clone();
    tokio::spawn(async move {
        let state_log = state_c.clone();
        let jid = job_id_c.clone();
        let res = saisoe_box::install_official_claude_native(
            &state_c.prefix_dir,
            &state_c.target_pkg,
            None,
            None,
            move |line| {
                state_log.emit(WsBroadcast::PkgLog {
                    job_id: jid.clone(),
                    line,
                    done: false,
                    error: None,
                });
            },
        )
        .await;
        match res {
            Ok(installed) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!(
                        "Done. Official Claude Code {} ready at {}",
                        installed.version, installed.wrapper_path
                    ),
                    done: true,
                    error: None,
                });
            }
            Err(e) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!("Claude Code download failed: {e:#}"),
                    done: true,
                    error: Some(format!("{e:#}")),
                });
            }
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

async fn get_agy_native_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(saisoe_box::inspect_native_agy_status(&state.prefix_dir)).into_response()
}

async fn install_agy_native(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let job_id = Uuid::new_v4().to_string();
    let job_id_c = job_id.clone();
    let state_c = state.clone();
    tokio::spawn(async move {
        let state_log = state_c.clone();
        let jid = job_id_c.clone();
        let res = saisoe_box::install_official_agy_native(
            &state_c.prefix_dir,
            &state_c.target_pkg,
            None,
            None,
            move |line| {
                state_log.emit(WsBroadcast::PkgLog {
                    job_id: jid.clone(),
                    line,
                    done: false,
                    error: None,
                });
            },
        )
        .await;
        match res {
            Ok(installed) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!(
                        "Done. AGY CLI {} ready at {}",
                        installed.version, installed.wrapper_path
                    ),
                    done: true,
                    error: None,
                });
            }
            Err(e) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!("AGY CLI download failed: {e:#}"),
                    done: true,
                    error: Some(format!("{e:#}")),
                });
            }
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

async fn get_codex_native_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(saisoe_box::inspect_native_codex_status(&state.prefix_dir)).into_response()
}

async fn install_codex_native(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let job_id = Uuid::new_v4().to_string();
    let job_id_c = job_id.clone();
    let state_c = state.clone();
    tokio::spawn(async move {
        let state_log = state_c.clone();
        let jid = job_id_c.clone();
        let res = saisoe_box::install_official_codex_native(
            &state_c.prefix_dir,
            &state_c.target_pkg,
            None,
            None,
            move |line| {
                state_log.emit(WsBroadcast::PkgLog {
                    job_id: jid.clone(),
                    line,
                    done: false,
                    error: None,
                });
            },
        )
        .await;
        match res {
            Ok(installed) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!(
                        "Done. Codex CLI {} ready at {}",
                        installed.version, installed.wrapper_path
                    ),
                    done: true,
                    error: None,
                });
            }
            Err(e) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!("Codex CLI download failed: {e:#}"),
                    done: true,
                    error: Some(format!("{e:#}")),
                });
            }
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

async fn get_engines_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(saisoe_box::inspect_all_native_engines(&state.prefix_dir)).into_response()
}

async fn install_engine_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(engine_id): AxumPath<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let id = engine_id.trim().to_ascii_lowercase();
    if !saisoe_box::is_known_engine_id(&id) {
        return err_resp(StatusCode::BAD_REQUEST, format!("unknown engine id: {id}"));
    }
    let job_id = Uuid::new_v4().to_string();
    let job_id_c = job_id.clone();
    let state_c = state.clone();
    tokio::spawn(async move {
        let state_log = state_c.clone();
        let jid = job_id_c.clone();
        let res = saisoe_box::install_native_engine_by_id(
            &id,
            &state_c.prefix_dir,
            &state_c.target_pkg,
            move |line| {
                state_log.emit(WsBroadcast::PkgLog {
                    job_id: jid.clone(),
                    line,
                    done: false,
                    error: None,
                });
            },
        )
        .await;
        match res {
            Ok(installed) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!(
                        "Done. {} {} ready ({})",
                        installed.id, installed.version, installed.detail
                    ),
                    done: true,
                    error: None,
                });
            }
            Err(e) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!("{id} install failed: {e:#}"),
                    done: true,
                    error: Some(format!("{e:#}")),
                });
            }
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

async fn uninstall_engine_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(engine_id): AxumPath<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let id = engine_id.trim().to_ascii_lowercase();
    if !saisoe_box::is_known_engine_id(&id) {
        return err_resp(StatusCode::BAD_REQUEST, format!("unknown engine id: {id}"));
    }
    match saisoe_box::uninstall_engine_by_id(&state.prefix_dir, &id) {
        Ok(removed) => Json(json!({ "ok": true, "id": id, "removed": removed })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct OpenUrlBody {
    url: String,
}

async fn host_open_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OpenUrlBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let u = body.url.trim();
    if !u.starts_with("https://") && !u.starts_with("http://") {
        return err_resp(StatusCode::BAD_REQUEST, "only http/https URLs allowed");
    }
    state.emit(WsBroadcast::OpenExternalUrl { url: u.to_string() });
    Json(json!({ "ok": true })).into_response()
}

// ---- Bridges ----

async fn list_bridges(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.list_bridges().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct BridgeBody {
    #[serde(default)]
    id: Option<String>,
    name: String,
    kind: String,
    #[serde(default = "default_host")]
    host: String,
    #[serde(default = "default_ssh_port")]
    port: u16,
    #[serde(default)]
    username: String,
    #[serde(default = "default_distro")]
    distro: String,
    #[serde(default = "default_tilde")]
    remote_workdir: String,
    #[serde(default = "default_claude_cmd")]
    command: String,
}

fn default_host() -> String {
    "127.0.0.1".into()
}
fn default_ssh_port() -> u16 {
    22
}
fn default_distro() -> String {
    String::new()
}
fn default_tilde() -> String {
    "~".into()
}
fn default_claude_cmd() -> String {
    "claude".into()
}

async fn upsert_bridge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<BridgeBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let cfg = BridgeConfig {
        id: body
            .id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        name: body.name,
        kind: BridgeKind::parse(&body.kind),
        host: body.host,
        port: body.port,
        username: body.username,
        distro: body.distro,
        remote_workdir: body.remote_workdir,
        command: body.command,
        created_at: Utc::now(),
    };
    match state.db.upsert_bridge(cfg).await {
        Ok(b) => Json(b).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn delete_bridge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match state.db.delete_bridge(id).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- Secrets & Settings ----

async fn get_secrets_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(state.secrets_status().await).into_response()
}

async fn update_secrets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<HashMap<String, String>>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let touches_nine_router = body.keys().any(|k| {
        matches!(
            k.as_str(),
            crate::nine_router::KEY_BASE_URL
                | crate::nine_router::KEY_API_KEY
                | crate::nine_router::KEY_MODEL
                // AGY source/model changes rewrite (or clean) the
                // AGY settings.json entries the same way.
                | crate::nine_router::KEY_AGY_SOURCE
                | crate::nine_router::KEY_AGY_MODEL
                | crate::nvidia_proxy::KEY_NVIDIA_API_KEYS
                | crate::nvidia_proxy::KEY_NVIDIA_MODEL
                // Routing mode/model changes must rewrite engine
                // configs too, or a stale 9router config would keep
                // engines on the cloud in offline mode.
                | crate::offline::KEY_OFFLINE_ACTIVE
                | crate::offline::KEY_OFFLINE_MODEL
                | crate::offline::KEY_OFFLINE_MODE
        )
    });
    let mut guard = state.secrets.write().await;
    for (k, v) in body {
        if KNOWN_SECRET_KEYS.contains(&k.as_str()) {
            if v.trim().is_empty() {
                guard.remove(&k);
            } else {
                guard.insert(k, v.trim().to_string());
            }
        }
    }
    drop(guard);
    if touches_nine_router {
        apply_nine_router_configs(&state).await;
    }
    Json(state.secrets_status().await).into_response()
}

/// Applies the saved 9router preset to engine config files. Failures are
/// reported per engine; the key never appears in the results.
pub async fn apply_nine_router_configs(state: &AppState) -> Vec<crate::nine_router::ApplyResult> {
    let preset = state.effective_nine_router_preset().await.ok().flatten();
    crate::nine_router::apply_preset_configs(&state.home_dir(), preset.as_ref())
}

async fn nine_router_status(state: &AppState) -> Value {
    let secrets = state.secrets_snapshot().await;
    let key = secrets
        .get(crate::nine_router::KEY_API_KEY)
        .map(String::as_str)
        .unwrap_or_default();
    let key_hint = if key.is_empty() {
        String::new()
    } else if key.len() <= 8 {
        "****".to_string()
    } else {
        format!("{}...{}", &key[..4], &key[key.len() - 4..])
    };
    let agy_source = crate::nine_router::agy_source_from_secrets(&secrets);
    let agy_model = secrets
        .get(crate::nine_router::KEY_AGY_MODEL)
        .cloned()
        .unwrap_or_default();
    match crate::nine_router::preset_from_secrets(&secrets) {
        Ok(Some(preset)) => json!({
            "configured": preset.is_active(),
            "base_url": preset.root,
            "model": preset.model,
            "agy_source": agy_source,
            "agy_model": agy_model,
            "key_configured": !key.is_empty(),
            "key_hint": key_hint,
            "error": Value::Null,
        }),
        Ok(None) => json!({
            "configured": false,
            "base_url": "",
            "model": secrets.get(crate::nine_router::KEY_MODEL).cloned().unwrap_or_default(),
            "agy_source": agy_source,
            "agy_model": agy_model,
            "key_configured": !key.is_empty(),
            "key_hint": key_hint,
            "error": Value::Null,
        }),
        Err(e) => json!({
            "configured": false,
            "base_url": secrets.get(crate::nine_router::KEY_BASE_URL).cloned().unwrap_or_default(),
            "model": secrets.get(crate::nine_router::KEY_MODEL).cloned().unwrap_or_default(),
            "agy_source": agy_source,
            "agy_model": agy_model,
            "key_configured": !key.is_empty(),
            "key_hint": key_hint,
            "error": e,
        }),
    }
}

async fn nine_router_autostart(state: &AppState) -> bool {
    state
        .db
        .get_setting(crate::nine_router_service::SETTING_AUTOSTART.into())
        .await
        .ok()
        .flatten()
        .is_some_and(|v| v == "1")
}

async fn nine_router_service_status(state: &AppState) -> Response {
    let autostart = nine_router_autostart(state).await;
    Json(
        crate::nine_router_service::status(
            &state.nine_router_service,
            &state.prefix_dir,
            autostart,
        )
        .await,
    )
    .into_response()
}

async fn get_nine_router_service(State(state): State<AppState>) -> Response {
    nine_router_service_status(&state).await
}

#[derive(serde::Deserialize)]
struct NineRouterServiceUpdate {
    autostart: Option<bool>,
}

async fn update_nine_router_service(
    State(state): State<AppState>,
    Json(body): Json<NineRouterServiceUpdate>,
) -> Response {
    if let Some(on) = body.autostart {
        let _ = state
            .db
            .set_setting(
                crate::nine_router_service::SETTING_AUTOSTART.into(),
                if on { "1".into() } else { "0".into() },
            )
            .await;
    }
    nine_router_service_status(&state).await
}

fn service_error(msg: String) -> Response {
    (
        axum::http::StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg })),
    )
        .into_response()
}

async fn install_nine_router_service(State(state): State<AppState>) -> Response {
    match crate::nine_router_service::install(&state.prefix_dir).await {
        Ok(_) => nine_router_service_status(&state).await,
        Err(e) => service_error(e),
    }
}

async fn start_nine_router_service(State(state): State<AppState>) -> Response {
    match crate::nine_router_service::start(&state.nine_router_service, &state.prefix_dir).await {
        Ok(()) => nine_router_service_status(&state).await,
        Err(e) => service_error(e),
    }
}

async fn stop_nine_router_service(State(state): State<AppState>) -> Response {
    let _ = crate::nine_router_service::stop(&state.nine_router_service).await;
    nine_router_service_status(&state).await
}

async fn restart_nine_router_service(State(state): State<AppState>) -> Response {
    let _ = crate::nine_router_service::stop(&state.nine_router_service).await;
    match crate::nine_router_service::start(&state.nine_router_service, &state.prefix_dir).await {
        Ok(()) => nine_router_service_status(&state).await,
        Err(e) => service_error(e),
    }
}

// ---------- Offline GGUF models ----------

async fn offline_status_response(state: &AppState) -> Response {
    let secrets = state.secrets_snapshot().await;
    let mode = crate::offline::routing_mode(&secrets);
    let preset_active = mode != "nine";
    let preset_model = secrets
        .get(crate::offline::KEY_OFFLINE_MODEL)
        .cloned()
        .unwrap_or_default();
    Json(
        crate::offline::status(
            &state.offline_service,
            &state.prefix_dir,
            preset_active,
            preset_model,
            mode,
            crate::offline::configured_context(&secrets),
        )
        .await,
    )
    .into_response()
}

async fn get_offline_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    offline_status_response(&state).await
}

#[derive(Deserialize)]
struct OfflineDownloadBody {
    #[serde(default)]
    catalog_id: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

async fn offline_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OfflineDownloadBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let (url, file, size, sha) = if let Some(id) = body.catalog_id.as_deref() {
        let Some(m) = crate::offline::CATALOG.iter().find(|m| m.id == id) else {
            return service_error(format!("Unknown catalog model: {id}"));
        };
        (
            format!(
                "https://huggingface.co/{}/resolve/main/{}",
                m.repo, m.file
            ),
            m.file.to_string(),
            m.size,
            Some(m.sha256.to_string()),
        )
    } else if let Some(url) = body.url.filter(|u| !u.trim().is_empty()) {
        let url = url.trim().to_string();
        // Accept a Hugging Face page/blob link and turn it into the
        // resolve (direct download) form.
        let url = url.replace("/blob/", "/resolve/");
        let file = url
            .split('?')
            .next()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        if !file.to_lowercase().ends_with(".gguf") {
            return service_error(
                "URL must point to a .gguf file (Hugging Face resolve link).".into(),
            );
        }
        (url, file, 0, body.sha256)
    } else {
        return service_error("Pick a catalog model or paste a GGUF URL.".into());
    };
    match crate::offline::start_download(
        &state.offline_service,
        &state.prefix_dir,
        url,
        file,
        size,
        sha,
    )
    .await
    {
        Ok(()) => offline_status_response(&state).await,
        Err(e) => service_error(e),
    }
}

async fn offline_download_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    crate::offline::cancel_download(&state.offline_service);
    offline_status_response(&state).await
}

#[derive(Deserialize)]
struct OfflinePathBody {
    #[serde(default)]
    path: String,
}

async fn offline_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OfflinePathBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match crate::offline::import_local(&state.prefix_dir, &body.path) {
        Ok(_) => offline_status_response(&state).await,
        Err(e) => service_error(e),
    }
}

#[derive(Deserialize)]
struct OfflineModelBody {
    #[serde(default)]
    model: String,
    #[serde(default)]
    active: Option<bool>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    context_size: Option<u32>,
    /// User confirmed the RAM warning shown before start.
    #[serde(default)]
    force: bool,
}

async fn offline_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OfflineModelBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match crate::offline::delete_model(&state.prefix_dir, body.model.trim()) {
        Ok(()) => offline_status_response(&state).await,
        Err(e) => service_error(e),
    }
}

async fn offline_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OfflineModelBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    // Explicit choice wins; otherwise the saved setting, otherwise
    // the RAM-aware default inside start(). The context that
    // actually started is saved so Settings and restarts agree.
    let secrets = state.secrets_snapshot().await;
    let ctx = body
        .context_size
        .or_else(|| crate::offline::configured_context(&secrets));
    match crate::offline::start(
        &state.offline_service,
        &state.prefix_dir,
        body.model.trim(),
        ctx,
        body.force,
    )
    .await
    {
        Ok(started_ctx) => {
            state.secrets.write().await.insert(
                crate::offline::KEY_OFFLINE_CTX.into(),
                started_ctx.to_string(),
            );
            offline_status_response(&state).await
        }
        Err(e) => service_error(e),
    }
}

/// Save the llama-server context size chosen in Settings. Takes
/// effect on the next Start (a running server keeps its context
/// until restarted; status reports both).
async fn offline_context(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OfflineModelBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let Some(ctx) = body
        .context_size
        .filter(|c| crate::offline::CONTEXT_CHOICES.contains(c))
    else {
        return service_error(format!(
            "Konteks tidak dikenal. Pilihan: {}.",
            crate::offline::CONTEXT_CHOICES
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    state
        .secrets
        .write()
        .await
        .insert(crate::offline::KEY_OFFLINE_CTX.into(), ctx.to_string());
    offline_status_response(&state).await
}

async fn offline_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let _ = crate::offline::stop(&state.offline_service).await;
    offline_status_response(&state).await
}

/// Point every engine at the offline model (or back to the saved
/// 9router preset). The 9router address/key/model are never touched.
async fn offline_use(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<OfflineModelBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mode = match body.mode.as_deref() {
        Some(m @ ("nine" | "offline" | "combo" | "combo_offline")) => m.to_string(),
        Some(other) => return service_error(format!("Unknown routing mode: {other}")),
        None => {
            if body.active.unwrap_or(true) {
                "offline".into()
            } else {
                "nine".into()
            }
        }
    };
    {
        let mut guard = state.secrets.write().await;
        if mode != "nine" {
            let model = if body.model.trim().is_empty() {
                guard
                    .get(crate::offline::KEY_OFFLINE_MODEL)
                    .cloned()
                    .unwrap_or_default()
            } else {
                body.model.trim().to_string()
            };
            if model.is_empty() {
                return service_error("Pick a downloaded model first.".into());
            }
            guard.insert(crate::offline::KEY_OFFLINE_MODEL.into(), model);
        }
        guard.insert(crate::offline::KEY_OFFLINE_MODE.into(), mode.clone());
        guard.insert(
            crate::offline::KEY_OFFLINE_ACTIVE.into(),
            if mode == "offline" { "1".into() } else { "0".into() },
        );
    }
    let applied = apply_nine_router_configs(&state).await;
    let mut resp = offline_status_response(&state).await;
    resp.headers_mut().insert(
        "x-saisoe-applied",
        header::HeaderValue::from_str(&applied.len().to_string()).unwrap(),
    );
    resp
}

async fn nine_router_dashboard_password(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, None) {
        return r;
    }
    match crate::nine_router_service::dashboard_password(&state.prefix_dir) {
        Ok(password) => Json(json!({ "password": password })).into_response(),
        Err(e) => service_error(e),
    }
}

#[derive(serde::Deserialize)]
struct NineRouterImport {
    path: Option<String>,
    delete_source: Option<bool>,
}

async fn import_nine_router_data(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<NineRouterImport>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, None) {
        return r;
    }
    let path = body
        .path
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "/sdcard/9router-pindah".into());
    match crate::nine_router_service::import_data(
        &state.nine_router_service,
        &state.prefix_dir,
        std::path::Path::new(path.trim()),
        body.delete_source.unwrap_or(true),
    )
    .await
    {
        Ok(result) => Json(json!({
            "files": result.files,
            "backup": result.backup,
            "source_deleted": result.source_deleted,
        }))
        .into_response(),
        Err(e) => service_error(e),
    }
}

async fn get_nine_router(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(nine_router_status(&state).await).into_response()
}

#[derive(Deserialize)]
struct UpdateNineRouterBody {
    #[serde(default)]
    base_url: String,
    /// `None` or empty keeps the saved key; use `clear` to remove everything.
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    model: String,
    /// AGY model source; `None` keeps the saved choice.
    #[serde(default)]
    agy_source: Option<String>,
    /// AGY-specific model/combo; `None` keeps it, empty clears it
    /// (AGY then follows the preset default model).
    #[serde(default)]
    agy_model: Option<String>,
    #[serde(default)]
    clear: bool,
}

async fn update_nine_router(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UpdateNineRouterBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if body.clear {
        let mut guard = state.secrets.write().await;
        guard.remove(crate::nine_router::KEY_BASE_URL);
        guard.remove(crate::nine_router::KEY_API_KEY);
        guard.remove(crate::nine_router::KEY_MODEL);
        drop(guard);
        let applied = apply_nine_router_configs(&state).await;
        let mut status = nine_router_status(&state).await;
        status["applied"] = json!(applied);
        return Json(status).into_response();
    }
    if let Some(source) = body.agy_source.as_deref().map(str::trim) {
        if source != crate::nine_router::AGY_SOURCE_BUILTIN
            && source != crate::nine_router::AGY_SOURCE_NINE_ROUTER
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "agy_source must be \"builtin\" or \"nine_router\"",
            );
        }
    }
    let root = match saisoe_core::nine_router::canonicalize_nine_router_root(&body.base_url) {
        Ok(root) => root,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    {
        let mut guard = state.secrets.write().await;
        guard.insert(crate::nine_router::KEY_BASE_URL.into(), root);
        if let Some(key) = body
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            guard.insert(crate::nine_router::KEY_API_KEY.into(), key.to_string());
        }
        let model = body.model.trim().to_string();
        if model.is_empty() {
            guard.remove(crate::nine_router::KEY_MODEL);
        } else {
            guard.insert(crate::nine_router::KEY_MODEL.into(), model);
        }
        if let Some(source) = body.agy_source.as_deref().map(str::trim) {
            guard.insert(
                crate::nine_router::KEY_AGY_SOURCE.into(),
                source.to_string(),
            );
        }
        if let Some(agy_model) = body.agy_model.as_deref().map(str::trim) {
            if agy_model.is_empty() {
                guard.remove(crate::nine_router::KEY_AGY_MODEL);
            } else {
                guard.insert(
                    crate::nine_router::KEY_AGY_MODEL.into(),
                    agy_model.to_string(),
                );
            }
        }
    }
    let applied = apply_nine_router_configs(&state).await;
    let mut status = nine_router_status(&state).await;
    status["applied"] = json!(applied);
    Json(status).into_response()
}

fn nvidia_backup_status(secrets: &std::collections::HashMap<String, String>) -> Value {
    let preset = crate::nvidia_proxy::nvidia_from_secrets(secrets);
    match preset {
        Some(p) => json!({
            "configured": p.is_active(),
            "key_count": p.keys.len(),
            "model": p.model,
        }),
        None => json!({ "configured": false, "key_count": 0, "model": "" }),
    }
}

async fn get_nvidia_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(nvidia_backup_status(&state.secrets_snapshot().await)).into_response()
}

#[derive(Deserialize)]
struct UpdateNvidiaBackupBody {
    /// Newline-joined keys. `None` or empty keeps the saved keys; use
    /// `clear` to remove keys and model.
    #[serde(default)]
    api_keys: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    clear: bool,
}

async fn update_nvidia_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UpdateNvidiaBackupBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    {
        let mut guard = state.secrets.write().await;
        if body.clear {
            guard.remove(crate::nvidia_proxy::KEY_NVIDIA_API_KEYS);
            guard.remove(crate::nvidia_proxy::KEY_NVIDIA_MODEL);
        } else {
            if let Some(keys) = body.api_keys.as_deref() {
                let parsed = crate::nvidia_proxy::parse_keys(keys);
                if !parsed.is_empty() {
                    guard.insert(
                        crate::nvidia_proxy::KEY_NVIDIA_API_KEYS.into(),
                        parsed.join("\n"),
                    );
                }
            }
            let model = body.model.trim().to_string();
            if model.is_empty() {
                guard.remove(crate::nvidia_proxy::KEY_NVIDIA_MODEL);
            } else {
                guard.insert(crate::nvidia_proxy::KEY_NVIDIA_MODEL.into(), model);
            }
        }
    }
    // Engine configs move between 9router direct and the daemon proxy.
    let applied = apply_nine_router_configs(&state).await;
    let mut status = nvidia_backup_status(&state.secrets_snapshot().await);
    status["applied"] = json!(applied);
    Json(status).into_response()
}

#[derive(Deserialize)]
struct ScanNineRouterBody {
    /// Address currently typed in the form; empty falls back to the saved one.
    #[serde(default)]
    base_url: String,
    /// Key currently typed in the form; empty falls back to the saved one.
    #[serde(default)]
    api_key: Option<String>,
}

async fn scan_nine_router_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<ScanNineRouterBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let secrets = state.secrets_snapshot().await;
    let raw_root = if body.base_url.trim().is_empty() {
        secrets
            .get(crate::nine_router::KEY_BASE_URL)
            .cloned()
            .unwrap_or_default()
    } else {
        body.base_url.trim().to_string()
    };
    if raw_root.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Fill in the 9router address first, then scan.",
        );
    }
    let root = match saisoe_core::nine_router::canonicalize_nine_router_root(&raw_root) {
        Ok(root) => root,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    let key = body
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .or_else(|| secrets.get(crate::nine_router::KEY_API_KEY).cloned())
        .unwrap_or_default();
    if key.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Paste the 9router key first, then scan.",
        );
    }
    match crate::model_scan::scan_nine_router(&root, key.trim()).await {
        Ok(models) => Json(json!({ "models": models, "count": models.len() })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct ScanNvidiaBody {
    /// Keys currently typed in the form; empty falls back to the saved ones.
    #[serde(default)]
    api_keys: Option<String>,
}

async fn scan_nvidia_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<ScanNvidiaBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mut keys = body
        .api_keys
        .as_deref()
        .map(crate::nvidia_proxy::parse_keys)
        .unwrap_or_default();
    if keys.is_empty() {
        let secrets = state.secrets_snapshot().await;
        if let Some(preset) = crate::nvidia_proxy::nvidia_from_secrets(&secrets) {
            keys = preset.keys;
        }
    }
    if keys.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Paste at least one NVIDIA key first, then scan.",
        );
    }
    match crate::model_scan::scan_nvidia(&keys).await {
        Ok(models) => Json(json!({ "models": models, "count": models.len() })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

// ---- Connectors (GitHub / Cloudflare) ----

async fn get_connectors(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(crate::connectors::connectors_status(
        &state.secrets_snapshot().await,
    ))
    .into_response()
}

#[derive(Deserialize)]
struct UpdateGithubConnectorBody {
    /// Empty keeps the saved token; `clear` removes token + status.
    #[serde(default)]
    token: Option<String>,
    /// Partial per-engine access toggles `{claude: bool, ...}`.
    #[serde(default)]
    access: Option<serde_json::Map<String, Value>>,
    #[serde(default)]
    clear: bool,
}

async fn update_github_connector(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UpdateGithubConnectorBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    {
        let mut guard = state.secrets.write().await;
        if let Some(access) = &body.access {
            let merged = crate::connectors::merge_access(
                &guard,
                crate::connectors::KEY_GITHUB_ACCESS,
                access,
            );
            if merged.is_empty() {
                guard.remove(crate::connectors::KEY_GITHUB_ACCESS);
            } else {
                guard.insert(crate::connectors::KEY_GITHUB_ACCESS.into(), merged);
            }
        }
        if body.clear {
            guard.remove(crate::connectors::KEY_GITHUB_TOKEN);
            guard.remove(crate::connectors::KEY_GITHUB_LABEL);
            guard.remove(crate::connectors::KEY_GITHUB_LAST_TEST);
        } else if let Some(token) = body
            .token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            guard.insert(
                crate::connectors::KEY_GITHUB_TOKEN.into(),
                token.to_string(),
            );
            guard.remove(crate::connectors::KEY_GITHUB_LABEL);
            guard.remove(crate::connectors::KEY_GITHUB_LAST_TEST);
        }
    }
    if !body.clear {
        crate::connectors::ensure_git_credential_helper(&state.prefix_dir, &state.home_dir());
    }
    Json(crate::connectors::connectors_status(
        &state.secrets_snapshot().await,
    ))
    .into_response()
}

#[derive(Deserialize, Default)]
struct TestConnectorBody {
    /// Typed-but-unsaved token to test; empty tests the saved one.
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
}

async fn test_github_connector(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<TestConnectorBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let secrets = state.secrets_snapshot().await;
    let token = body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(|| secrets.get(crate::connectors::KEY_GITHUB_TOKEN).cloned())
        .unwrap_or_default();
    if token.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Paste a GitHub token first, then test.",
        );
    }
    let outcome = crate::connectors::test_github(&token).await;
    // Record status only when testing the saved token.
    if body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .is_none()
    {
        let mut guard = state.secrets.write().await;
        guard.insert(
            crate::connectors::KEY_GITHUB_LAST_TEST.into(),
            crate::connectors::last_test_value(outcome.ok, &outcome.message),
        );
        if outcome.ok && !outcome.label.is_empty() {
            guard.insert(
                crate::connectors::KEY_GITHUB_LABEL.into(),
                outcome.label.clone(),
            );
        }
    }
    Json(json!({
        "ok": outcome.ok,
        "label": outcome.label,
        "message": outcome.message,
        "status": crate::connectors::connectors_status(&state.secrets_snapshot().await),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct UpdateCloudflareConnectorBody {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    access: Option<serde_json::Map<String, Value>>,
    #[serde(default)]
    clear: bool,
}

async fn update_cloudflare_connector(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UpdateCloudflareConnectorBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    {
        let mut guard = state.secrets.write().await;
        if let Some(access) = &body.access {
            let merged = crate::connectors::merge_access(
                &guard,
                crate::connectors::KEY_CLOUDFLARE_ACCESS,
                access,
            );
            if merged.is_empty() {
                guard.remove(crate::connectors::KEY_CLOUDFLARE_ACCESS);
            } else {
                guard.insert(crate::connectors::KEY_CLOUDFLARE_ACCESS.into(), merged);
            }
        }
        if body.clear {
            guard.remove(crate::connectors::KEY_CLOUDFLARE_TOKEN);
            guard.remove(crate::connectors::KEY_CLOUDFLARE_ACCOUNT_ID);
            guard.remove(crate::connectors::KEY_CLOUDFLARE_LABEL);
            guard.remove(crate::connectors::KEY_CLOUDFLARE_LAST_TEST);
        } else {
            if let Some(token) = body
                .token
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                guard.insert(
                    crate::connectors::KEY_CLOUDFLARE_TOKEN.into(),
                    token.to_string(),
                );
                guard.remove(crate::connectors::KEY_CLOUDFLARE_LABEL);
                guard.remove(crate::connectors::KEY_CLOUDFLARE_LAST_TEST);
            }
            if let Some(account) = body.account_id.as_deref().map(str::trim) {
                if !account.is_empty() {
                    guard.insert(
                        crate::connectors::KEY_CLOUDFLARE_ACCOUNT_ID.into(),
                        account.to_string(),
                    );
                }
            }
        }
    }
    Json(crate::connectors::connectors_status(
        &state.secrets_snapshot().await,
    ))
    .into_response()
}

async fn test_cloudflare_connector(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<TestConnectorBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let secrets = state.secrets_snapshot().await;
    let typed = body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let token = typed
        .map(str::to_string)
        .or_else(|| {
            secrets
                .get(crate::connectors::KEY_CLOUDFLARE_TOKEN)
                .cloned()
        })
        .unwrap_or_default();
    if token.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Paste a Cloudflare API token first, then test.",
        );
    }
    let account_id = body
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .or_else(|| {
            secrets
                .get(crate::connectors::KEY_CLOUDFLARE_ACCOUNT_ID)
                .cloned()
        })
        .unwrap_or_default();
    let outcome = crate::connectors::test_cloudflare(&token, &account_id).await;
    if typed.is_none() {
        let mut guard = state.secrets.write().await;
        guard.insert(
            crate::connectors::KEY_CLOUDFLARE_LAST_TEST.into(),
            crate::connectors::last_test_value(outcome.ok, &outcome.message),
        );
        if outcome.ok && !outcome.label.is_empty() {
            guard.insert(
                crate::connectors::KEY_CLOUDFLARE_LABEL.into(),
                outcome.label.clone(),
            );
        }
    }
    Json(json!({
        "ok": outcome.ok,
        "label": outcome.label,
        "message": outcome.message,
        "status": crate::connectors::connectors_status(&state.secrets_snapshot().await),
    }))
    .into_response()
}

async fn get_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let max_workers = *state.max_workers.read().await;
    let default_provider = state
        .db
        .get_setting("default_provider".into())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "anthropic".into());
    let default_model = state
        .db
        .get_setting("default_model".into())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let permission_profile = state
        .db
        .get_setting(crate::state::SETTING_PERMISSION_PROFILE.into())
        .await
        .ok()
        .flatten()
        .map(|s| crate::state::normalize_permission_profile(&s))
        .unwrap_or("workspace");
    Json(json!({
        "max_workers": max_workers,
        "default_provider": default_provider,
        "default_model": default_model,
        "permission_profile": permission_profile
    }))
    .into_response()
}

#[derive(Deserialize)]
struct UpdateSettingsBody {
    max_workers: Option<usize>,
    default_provider: Option<String>,
    default_model: Option<String>,
    permission_profile: Option<String>,
}

async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UpdateSettingsBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if let Some(cap) = body.max_workers {
        *state.max_workers.write().await = cap.clamp(1, 10);
        let _ = state
            .db
            .set_setting("max_workers".into(), cap.clamp(1, 10).to_string())
            .await;
    }
    if let Some(p) = body.default_provider {
        let _ = state.db.set_setting("default_provider".into(), p).await;
    }
    if let Some(m) = body.default_model {
        let _ = state.db.set_setting("default_model".into(), m).await;
    }
    if let Some(prof) = body.permission_profile {
        let normalized = crate::state::normalize_permission_profile(&prof);
        let _ = state
            .db
            .set_setting(
                crate::state::SETTING_PERMISSION_PROFILE.into(),
                normalized.into(),
            )
            .await;
    }
    get_settings(State(state), headers, Query(q)).await
}

// ---- Hybrid OTA Updates ----

async fn build_ota_snapshot(state: &AppState) -> crate::ota::OtaStatusSnapshot {
    let feed_url = state
        .db
        .get_setting(crate::ota::SETTING_OTA_FEED_URL.into())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(crate::ota::default_feed_url);
    let auto_check = state
        .db
        .get_setting(crate::ota::SETTING_OTA_AUTO_CHECK.into())
        .await
        .ok()
        .flatten()
        .map(|v| v != "false" && v != "0")
        .unwrap_or(true);
    let resolved_feed_url = if feed_url.trim().is_empty() {
        String::new()
    } else {
        crate::ota::resolve_feed_url(&feed_url).unwrap_or_default()
    };
    let (web_version, web_is_ota) = crate::ota::current_web_version(&state.web_dir);
    let web_has_backup = crate::ota::web_backup_dir(&state.web_dir)
        .join("index.html")
        .exists();
    // Pending state recorded before an APK update must not resurrect an
    // already-installed (or older) update prompt: re-derive the flags
    // against the installed version and drop a stale downloaded APK.
    let mut last_check = state.ota_last_check.read().await.clone();
    if let Some(check) = last_check.as_mut() {
        crate::ota::sanitize_check_result(check, &web_version);
    }
    let last_error = state.ota_last_error.read().await.clone();
    let downloaded_apk = state.ota_downloaded_apk.read().await.clone().filter(|apk| {
        crate::ota::compare_semver(&apk.version, crate::ota::CURRENT_APP_VERSION)
            == std::cmp::Ordering::Greater
    });
    crate::ota::OtaStatusSnapshot {
        app_version: crate::ota::CURRENT_APP_VERSION.to_string(),
        version_code: crate::ota::CURRENT_VERSION_CODE,
        web_version,
        web_is_ota,
        web_has_backup,
        feed_url,
        resolved_feed_url,
        auto_check,
        last_check,
        last_error,
        downloaded_apk,
    }
}

async fn get_ota_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(build_ota_snapshot(&state).await).into_response()
}

#[derive(Deserialize)]
struct UpdateOtaConfigBody {
    feed_url: Option<String>,
    auto_check: Option<bool>,
}

async fn update_ota_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<UpdateOtaConfigBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if let Some(raw_feed) = body.feed_url {
        let trimmed = raw_feed.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(e) = crate::ota::resolve_feed_url(&trimmed) {
                return err_resp(StatusCode::BAD_REQUEST, e);
            }
        }
        let _ = state
            .db
            .set_setting(crate::ota::SETTING_OTA_FEED_URL.into(), trimmed)
            .await;
        *state.ota_last_check.write().await = None;
        *state.ota_last_error.write().await = None;
    }
    if let Some(auto) = body.auto_check {
        let _ = state
            .db
            .set_setting(
                crate::ota::SETTING_OTA_AUTO_CHECK.into(),
                if auto { "true" } else { "false" }.to_string(),
            )
            .await;
    }
    Json(build_ota_snapshot(&state).await).into_response()
}

#[derive(Deserialize, Default)]
struct CheckOtaBody {
    feed_url: Option<String>,
}

async fn check_ota_updates(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    body: Option<Json<CheckOtaBody>>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let override_url = body.and_then(|b| b.0.feed_url).unwrap_or_default();
    let feed = if !override_url.trim().is_empty() {
        override_url.trim().to_string()
    } else {
        state
            .db
            .get_setting(crate::ota::SETTING_OTA_FEED_URL.into())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(crate::ota::default_feed_url)
    };
    if feed.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "No update feed configured. Enter owner/repo or a manifest URL in Settings.",
        );
    }
    match crate::ota::check_for_updates(&feed, &state.web_dir).await {
        Ok(res) => {
            *state.ota_last_check.write().await = Some(res.clone());
            *state.ota_last_error.write().await = None;
            Json(res).into_response()
        }
        Err(e) => {
            *state.ota_last_error.write().await = Some(e.to_string());
            err_resp(StatusCode::BAD_GATEWAY, e)
        }
    }
}

async fn apply_ota_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let check = match state.ota_last_check.read().await.clone() {
        Some(c) => c,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "Check for updates before applying a Web UI update.",
            );
        }
    };
    let artifact = match check.manifest.web.clone() {
        Some(w) => w,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "Manifest has no web bundle artifact.",
            )
        }
    };
    if check.web_requires_app_update {
        return err_resp(
            StatusCode::CONFLICT,
            "This Web UI update requires updating the app APK first.",
        );
    }
    if crate::ota::compare_semver(&artifact.version, crate::ota::CURRENT_APP_VERSION)
        != std::cmp::Ordering::Greater
    {
        return err_resp(
            StatusCode::CONFLICT,
            "That Web UI bundle is not newer than the installed app; check for updates again.",
        );
    }
    let pkg_id = state.target_pkg.as_str().to_string();
    let state_emit = state.clone();
    match crate::ota::apply_web_bundle(
        &check.resolved_feed_url,
        &artifact,
        &state.web_dir,
        &pkg_id,
        move |stage, percent, message| {
            state_emit.emit(WsBroadcast::OtaProgress {
                target: "web".into(),
                stage: stage.into(),
                percent,
                message,
            });
        },
    )
    .await
    {
        Ok(meta) => {
            let mut updated_check = check;
            updated_check.web_version = meta.web_version.clone();
            updated_check.web_update_available = false;
            *state.ota_last_check.write().await = Some(updated_check);
            *state.ota_last_error.write().await = None;
            Json(json!({
                "ok": true,
                "web_version": meta.web_version,
                "sha256": meta.sha256,
                "reload_required": true,
            }))
            .into_response()
        }
        Err(e) => {
            state.emit(WsBroadcast::OtaProgress {
                target: "web".into(),
                stage: "error".into(),
                percent: 0,
                message: e.to_string(),
            });
            *state.ota_last_error.write().await = Some(e.to_string());
            err_resp(StatusCode::BAD_GATEWAY, e)
        }
    }
}

async fn rollback_ota_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    match crate::ota::rollback_web_bundle(&state.web_dir) {
        Ok(ver) => {
            *state.ota_last_check.write().await = None;
            *state.ota_last_error.write().await = None;
            Json(json!({
                "ok": true,
                "web_version": ver,
                "reload_required": true,
            }))
            .into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn download_ota_apk(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let check = match state.ota_last_check.read().await.clone() {
        Some(c) => c,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "Check for updates before downloading an APK.",
            );
        }
    };
    let artifact = match check.manifest.app.clone() {
        Some(a) => a,
        None => return err_resp(StatusCode::BAD_REQUEST, "Manifest has no app APK artifact."),
    };
    let not_newer =
        match crate::ota::compare_semver(&artifact.version, crate::ota::CURRENT_APP_VERSION) {
            std::cmp::Ordering::Greater => false,
            std::cmp::Ordering::Equal => artifact
                .version_code
                .map(|code| code <= crate::ota::CURRENT_VERSION_CODE)
                .unwrap_or(true),
            std::cmp::Ordering::Less => true,
        };
    if not_newer {
        return err_resp(
            StatusCode::CONFLICT,
            "That APK is not newer than the installed app; check for updates again.",
        );
    }
    let state_emit = state.clone();
    match crate::ota::download_apk(
        &check.resolved_feed_url,
        &artifact,
        &state.data_dir,
        move |stage, percent, message| {
            state_emit.emit(WsBroadcast::OtaProgress {
                target: "app".into(),
                stage: stage.into(),
                percent,
                message,
            });
        },
    )
    .await
    {
        Ok(info) => {
            *state.ota_downloaded_apk.write().await = Some(info.clone());
            *state.ota_last_error.write().await = None;
            Json(info).into_response()
        }
        Err(e) => {
            state.emit(WsBroadcast::OtaProgress {
                target: "app".into(),
                stage: "error".into(),
                percent: 0,
                message: e.to_string(),
            });
            *state.ota_last_error.write().await = Some(e.to_string());
            err_resp(StatusCode::BAD_GATEWAY, e)
        }
    }
}

// ---- Packages (saisoe-box) ----

async fn pkg_catalog(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mgr = PkgManager::new(
        state.prefix_dir.clone(),
        state.target_pkg.clone(),
        std::env::var("SAISOE_TERMUX_REPO").ok(),
    );
    let index = mgr.load_index_map().unwrap_or_default();
    let mut presets: Vec<Value> = PRESETS
        .iter()
        .map(|(n, d)| {
            let rec = index.get(*n);
            json!({
                "name": n,
                "description": d,
                "version": rec.map(|r| r.version.clone()),
                "size": rec.map(|r| r.size),
            })
        })
        .collect();
    // Wrangler is not a Termux .deb: it installs via npm into the prefix
    // (see saisoe_box::wrangler). Surface it as a preset card anyway.
    let wrangler_version = installed_wrangler_version(&state.prefix_dir);
    presets.push(json!({
        "name": "wrangler",
        "description": WRANGLER_DESCRIPTION,
        "version": wrangler_version,
        "size": Value::Null,
    }));
    let mut installed: Vec<Value> = mgr
        .verified_installed()
        .into_iter()
        .map(|i| serde_json::to_value(i).unwrap_or(Value::Null))
        .collect();
    // Half-failed installs (package.json only) must not read installed.
    if let Some(version) = wrangler_version.filter(|_| wrangler_ready(&state.prefix_dir)) {
        installed.push(json!({
            "package": "wrangler",
            "version": version,
            "files_count": 0,
            "installed_at": "",
        }));
    }
    Json(json!({
        "presets": presets,
        "installed": installed,
        "prefix_dir": state.prefix_dir,
    }))
    .into_response()
}

async fn pkg_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mgr = PkgManager::new(
        state.prefix_dir.clone(),
        state.target_pkg.clone(),
        std::env::var("SAISOE_TERMUX_REPO").ok(),
    );
    match mgr.search(q.q.as_deref().unwrap_or("")) {
        Ok(list) => Json(list).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn pkg_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mgr = PkgManager::new(
        state.prefix_dir.clone(),
        state.target_pkg.clone(),
        std::env::var("SAISOE_TERMUX_REPO").ok(),
    );
    match mgr.update().await {
        Ok(count) => Json(json!({ "ok": true, "packages_indexed": count })).into_response(),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct PkgInstallBody {
    packages: Vec<String>,
    /// Reinstall button: force-reinstall even when verified installed.
    #[serde(default)]
    force: bool,
}

async fn pkg_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<PkgInstallBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if body.packages.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "packages list is empty");
    }
    let job_id = Uuid::new_v4().to_string();
    let job_id_c = job_id.clone();
    let state_c = state.clone();
    let pkgs = body.packages;
    let force = body.force;
    tokio::spawn(async move {
        let log = |state: &AppState, job_id: &str, line: String| {
            state.emit(WsBroadcast::PkgLog {
                job_id: job_id.to_string(),
                line,
                done: false,
                error: None,
            });
        };
        // Wrangler installs via npm, not a Termux .deb; everything else
        // goes through the package manager as before.
        let wants_wrangler = pkgs.iter().any(|p| p == "wrangler");
        let deb_pkgs: Vec<String> = pkgs.iter().filter(|p| *p != "wrangler").cloned().collect();
        let res: anyhow::Result<usize> = async {
            let mut count = 0usize;
            if !deb_pkgs.is_empty() {
                let mgr = PkgManager::new(
                    state_c.prefix_dir.clone(),
                    state_c.target_pkg.clone(),
                    std::env::var("SAISOE_TERMUX_REPO").ok(),
                );
                let state_log = state_c.clone();
                let jid = job_id_c.clone();
                let force_names: Vec<String> = if force { deb_pkgs.clone() } else { Vec::new() };
                let installed = mgr
                    .install_force(&deb_pkgs, &force_names, move |line| {
                        log(&state_log, &jid, line)
                    })
                    .await?;
                count += installed.len();
            }
            if wants_wrangler {
                let state_log = state_c.clone();
                let jid = job_id_c.clone();
                install_wrangler(
                    &state_c.prefix_dir,
                    &state_c.target_pkg,
                    std::env::var("SAISOE_TERMUX_REPO").ok(),
                    move |line| log(&state_log, &jid, line),
                )
                .await?;
                count += 1;
            }
            Ok(count)
        }
        .await;
        match res {
            Ok(count) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!("Done. Installed {count} package(s)."),
                    done: true,
                    error: None,
                });
            }
            Err(e) => {
                state_c.emit(WsBroadcast::PkgLog {
                    job_id: job_id_c,
                    line: format!("Install failed: {e:#}"),
                    done: true,
                    error: Some(format!("{e:#}")),
                });
            }
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

async fn pkg_uninstall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<PkgInstallBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if body.packages.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "packages list is empty");
    }
    let mgr = PkgManager::new(
        state.prefix_dir.clone(),
        state.target_pkg.clone(),
        std::env::var("SAISOE_TERMUX_REPO").ok(),
    );
    let mut results = Vec::new();
    for name in &body.packages {
        let res = if name == "wrangler" {
            uninstall_wrangler(&state.prefix_dir)
        } else {
            mgr.uninstall(name)
        };
        match res {
            Ok(removed) => results.push(json!({
                "package": name, "ok": true, "removed": removed,
                "note": "shared dependencies kept",
            })),
            Err(e) => results.push(json!({
                "package": name, "ok": false, "error": format!("{e:#}"),
            })),
        }
    }
    Json(json!({ "ok": true, "results": results })).into_response()
}

// ---- WebSockets ----

async fn ws_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    ws.on_upgrade(move |socket| handle_ws_events(socket, state))
}

async fn handle_ws_events(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.event_tx.subscribe();

    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(ev) => {
                        if let Ok(json_str) = serde_json::to_string(&ev) {
                            if sender.send(Message::Text(json_str)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Ping(p))) => {
                        let _ = sender.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

async fn ws_pty(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(pty_id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    ws.on_upgrade(move |socket| handle_ws_pty(socket, state, pty_id))
}

async fn handle_ws_pty(socket: WebSocket, state: AppState, pty_id: String) {
    let (mut sender, mut receiver) = socket.split();

    let snapshot = match state.pty.snapshot(&pty_id) {
        Ok(b) => b,
        Err(e) => {
            let _ = sender
                .send(Message::Text(format!("\r\n[PTY unavailable: {e}]\r\n")))
                .await;
            return;
        }
    };
    if !snapshot.is_empty() {
        let _ = sender.send(Message::Binary(snapshot)).await;
    }

    let mut rx = match state.pty.subscribe(&pty_id) {
        Ok(r) => r,
        Err(_) => return,
    };

    loop {
        tokio::select! {
            out = rx.recv() => {
                match out {
                    Ok(PtyBroadcast::Output(bytes)) => {
                        if sender.send(Message::Binary(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Ok(PtyBroadcast::Status(st)) => {
                        let msg = json!({ "type": "status", "status": st }).to_string();
                        let _ = sender.send(Message::Text(msg)).await;
                    }
                    Ok(PtyBroadcast::Exit(code)) => {
                        let msg = json!({ "type": "exit", "code": code }).to_string();
                        let _ = sender.send(Message::Text(msg)).await;
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Binary(b))) => {
                        let _ = state.pty.write(&pty_id, &b);
                    }
                    Some(Ok(Message::Text(t))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&t) {
                            if val.get("type").and_then(Value::as_str) == Some("resize") {
                                let rows = val.get("rows").and_then(Value::as_u64).unwrap_or(24) as u16;
                                let cols = val.get("cols").and_then(Value::as_u64).unwrap_or(80) as u16;
                                let _ = state.pty.resize(&pty_id, rows, cols);
                                continue;
                            }
                            if val.get("type").and_then(Value::as_str) == Some("input") {
                                if let Some(data) = val.get("data").and_then(Value::as_str) {
                                    let _ = state.pty.write(&pty_id, data.as_bytes());
                                    continue;
                                }
                            }
                        }
                        let _ = state.pty.write(&pty_id, t.as_bytes());
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

// ---- Agent browser (Settings → Browser, saisoe-ctl browser_* tools) ----

#[derive(Debug, Deserialize)]
struct BrowserCommandBody {
    action: String,
    #[serde(default)]
    args: Value,
}

async fn browser_command_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<BrowserCommandBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let action = body.action.trim().to_string();
    let args = match crate::browser::validate_action(&action, &body.args) {
        Ok(a) => a,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    if action == "status" {
        return Json(json!({ "ok": true, "result": state.browser.status() })).into_response();
    }
    let screenshot_req = args.get("path").and_then(Value::as_str).map(str::to_string);
    let (id, rx) = state.browser.enqueue(&action, args);
    state.emit(WsBroadcast::BrowserCommand {
        id: id.clone(),
        action: action.clone(),
    });
    let waited = tokio::time::timeout(
        std::time::Duration::from_secs(crate::browser::COMMAND_TIMEOUT_SECS),
        rx,
    )
    .await;
    match waited {
        Ok(Ok(Ok(mut result))) => {
            crate::browser::truncate_text(&mut result);
            if action == "screenshot" {
                match save_browser_screenshot(&state, &mut result, screenshot_req.as_deref()) {
                    Ok(()) => {}
                    Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
                }
            }
            Json(json!({ "ok": true, "result": result })).into_response()
        }
        Ok(Ok(Err(e))) => err_resp(StatusCode::BAD_GATEWAY, e),
        Ok(Err(_)) => err_resp(StatusCode::BAD_GATEWAY, "browser command was dropped"),
        Err(_) => {
            state.browser.forget(&id);
            err_resp(
                StatusCode::GATEWAY_TIMEOUT,
                "browser did not answer in time; is the SaIsoE Code app in the foreground?",
            )
        }
    }
}

fn save_browser_screenshot(
    state: &AppState,
    result: &mut Value,
    requested: Option<&str>,
) -> Result<(), String> {
    let b64 = result
        .get("png_base64")
        .and_then(Value::as_str)
        .ok_or("browser screenshot returned no PNG data")?
        .to_string();
    let bytes = base64_decode(&b64)?;
    if bytes.len() > crate::browser::MAX_SCREENSHOT_BYTES {
        return Err("browser screenshot is too large".to_string());
    }
    if !bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Err("browser screenshot is not a PNG".to_string());
    }
    let path = crate::browser::screenshot_path(&state.home_dir(), requested)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    if let Some(obj) = result.as_object_mut() {
        obj.remove("png_base64");
        obj.insert("path".into(), json!(path.to_string_lossy()));
        obj.insert("size".into(), json!(bytes.len()));
    }
    Ok(())
}

/// Android BrowserActivity polls this (host token only; agent tokens are
/// limited to /api/browser/command by agent_may_call).
async fn browser_next_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(json!({ "command": state.browser.next() })).into_response()
}

#[derive(Debug, Deserialize)]
struct BrowserResultBody {
    id: String,
    ok: bool,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: String,
}

async fn browser_result_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<BrowserResultBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    if body.ok {
        state.browser.resolve(&body.id, Ok(body.result));
    } else {
        let msg = if body.error.is_empty() {
            "browser command failed".to_string()
        } else {
            body.error
        };
        state.browser.resolve(&body.id, Err(msg));
    }
    Json(json!({ "ok": true })).into_response()
}

async fn browser_status_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(json!({ "ok": true, "result": state.browser.status() })).into_response()
}

#[derive(Debug, Deserialize)]
struct BrowserVisibilityBody {
    visible: bool,
}

/// BrowserActivity foreground/background report: minimize keeps the page
/// alive, reopening shows the same page. Only Stop closes it.
async fn browser_visibility_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<BrowserVisibilityBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    state.browser.set_minimized(!body.visible);
    Json(json!({ "ok": true, "result": state.browser.status() })).into_response()
}

async fn browser_stop_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    state.browser.stop_all();
    state.emit(WsBroadcast::BrowserCommand {
        id: "br-stop".to_string(),
        action: "close".to_string(),
    });
    Json(json!({ "ok": true, "result": state.browser.status() })).into_response()
}

// ---- Shared MCP servers + skills (Settings → MCP / Skills) ----

async fn load_mcp_servers(state: &AppState) -> Vec<crate::mcp_skills::McpServer> {
    state
        .db
        .get_setting(crate::mcp_skills::SETTING_MCP_SERVERS.into())
        .await
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

async fn save_mcp_servers(
    state: &AppState,
    servers: &[crate::mcp_skills::McpServer],
) -> Result<(), String> {
    let text = serde_json::to_string(servers).map_err(|e| e.to_string())?;
    state
        .db
        .set_setting(crate::mcp_skills::SETTING_MCP_SERVERS.into(), text)
        .await
        .map_err(|e| e.to_string())
}

/// Syncs enabled MCP servers into engine configs and records which names we
/// manage, so disable/delete cleans up exactly our entries.
async fn sync_mcp(
    state: &AppState,
    servers: &[crate::mcp_skills::McpServer],
) -> Vec<crate::mcp_skills::SyncResult> {
    let managed_prev: Vec<String> = state
        .db
        .get_setting(crate::mcp_skills::SETTING_MCP_MANAGED.into())
        .await
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let results = crate::mcp_skills::sync_mcp_configs(
        &state.home_dir(),
        servers,
        &managed_prev,
        state.saisoe_ctl_path.as_deref(),
    );
    let managed_now: Vec<String> = servers
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.id.clone())
        .collect();
    if let Ok(text) = serde_json::to_string(&managed_now) {
        let _ = state
            .db
            .set_setting(crate::mcp_skills::SETTING_MCP_MANAGED.into(), text)
            .await;
    }
    results
}

async fn mcp_public(state: &AppState, servers: &[crate::mcp_skills::McpServer]) -> Value {
    let secrets = state.secrets_snapshot().await;
    let list: Vec<Value> = servers
        .iter()
        .map(|s| {
            let env_configured: Vec<&String> = s
                .env_names
                .iter()
                .filter(|n| {
                    secrets
                        .get(&crate::mcp_skills::env_secret_key(&s.id, n))
                        .is_some_and(|v| !v.is_empty())
                })
                .collect();
            let headers_configured: Vec<&String> = s
                .header_names
                .iter()
                .filter(|n| {
                    secrets
                        .get(&crate::mcp_skills::hdr_secret_key(&s.id, n))
                        .is_some_and(|v| !v.is_empty())
                })
                .collect();
            json!({
                "id": s.id,
                "name": s.name,
                "transport": s.transport,
                "command": s.command,
                "args": s.args,
                "env_names": s.env_names,
                "env_configured": env_configured,
                "url": s.url,
                "header_names": s.header_names,
                "headers_configured": headers_configured,
                "enabled": s.enabled,
            })
        })
        .collect();
    let presets: Vec<Value> = crate::mcp_skills::MCP_PRESETS
        .iter()
        .map(|p| {
            let mut v = serde_json::to_value(p).unwrap_or_else(|_| json!({}));
            v["runtime_available"] = json!(crate::mcp_skills::runtime_available(
                &state.prefix_dir,
                p.runtime
            ));
            v["installed"] = json!(servers.iter().any(|s| s.id == p.id));
            v
        })
        .collect();
    json!({
        "servers": list,
        "engines": crate::mcp_skills::ENGINE_SUPPORT,
        "presets": presets,
    })
}

/// Re-syncs MCP engine configs and re-spreads enabled skills on daemon
/// start (fresh prefix, app update, engine installed later).
pub async fn refresh_mcp_and_skills(state: &AppState) {
    let _ = crate::mcp_skills::write_mcp_preset_wrappers(&state.prefix_dir);
    let mut servers = load_mcp_servers(state).await;
    if crate::mcp_skills::migrate_preset_servers(&mut servers) {
        let _ = save_mcp_servers(state, &servers).await;
    }
    // Always sync, even with no user servers: the built-in saisoe-ctl
    // entry must land in AGY's mcp_config.json on every daemon start.
    {
        for applied in sync_mcp(state, &servers).await {
            if !applied.ok {
                tracing::warn!(
                    "MCP sync: {} config not applied: {}",
                    applied.engine,
                    applied.detail
                );
            }
        }
    }
    let home = state.home_dir();
    for applied in crate::mcp_skills::sync_browser_instruction_files(&home) {
        if !applied.ok {
            tracing::warn!(
                "browser-first instruction: {} not applied: {}",
                applied.engine,
                applied.detail
            );
        }
    }
    let seeded = crate::mcp_skills::seed_bundled_skills(&home);
    if !seeded.is_empty() {
        tracing::info!("seeded {} bundled skill(s)", seeded.len());
    }
    for skill in crate::mcp_skills::list_skills(&home) {
        let _ = crate::mcp_skills::spread_skill(&home, &skill.name, skill.enabled);
    }
}

async fn list_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let servers = load_mcp_servers(&state).await;
    Json(mcp_public(&state, &servers).await).into_response()
}

#[derive(Debug, Deserialize)]
struct McpUpsertBody {
    id: String,
    name: String,
    transport: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    /// Env values; empty string keeps the saved value, null deletes.
    #[serde(default)]
    env: HashMap<String, Option<String>>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    headers: HashMap<String, Option<String>>,
    #[serde(default = "default_true_body")]
    enabled: bool,
}

fn default_true_body() -> bool {
    true
}

async fn upsert_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<McpUpsertBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mut env_names: Vec<String> = body.env.keys().cloned().collect();
    env_names.sort();
    let mut header_names: Vec<String> = body.headers.keys().cloned().collect();
    header_names.sort();
    let server = crate::mcp_skills::McpServer {
        id: body.id.trim().to_lowercase(),
        name: body.name.trim().to_string(),
        transport: body.transport.trim().to_string(),
        command: body.command.trim().to_string(),
        args: body.args,
        env_names,
        url: body.url.trim().to_string(),
        header_names,
        enabled: body.enabled,
    };
    if let Err(e) = crate::mcp_skills::validate_server(&server) {
        return err_resp(StatusCode::BAD_REQUEST, e);
    }
    // Store secret values in the daemon secrets map (UI also saves them to
    // the Android vault under the same keys). Never in the registry JSON.
    {
        let mut guard = state.secrets.write().await;
        for (name, value) in &body.env {
            let key = crate::mcp_skills::env_secret_key(&server.id, name);
            match value {
                Some(v) if !v.is_empty() => {
                    guard.insert(key, v.clone());
                }
                Some(_) => {} // empty = keep saved
                None => {
                    guard.remove(&key);
                }
            }
        }
        for (name, value) in &body.headers {
            let key = crate::mcp_skills::hdr_secret_key(&server.id, name);
            match value {
                Some(v) if !v.is_empty() => {
                    guard.insert(key, v.clone());
                }
                Some(_) => {}
                None => {
                    guard.remove(&key);
                }
            }
        }
    }
    let mut servers = load_mcp_servers(&state).await;
    match servers.iter_mut().find(|s| s.id == server.id) {
        Some(slot) => *slot = server,
        None => servers.push(server),
    }
    if let Err(e) = save_mcp_servers(&state, &servers).await {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let _ = crate::mcp_skills::write_mcp_preset_wrappers(&state.prefix_dir);
    let sync = sync_mcp(&state, &servers).await;
    let mut out = mcp_public(&state, &servers).await;
    out["sync"] = json!(sync);
    Json(out).into_response()
}

async fn delete_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let mut servers = load_mcp_servers(&state).await;
    let before = servers.len();
    servers.retain(|s| s.id != id);
    if servers.len() == before {
        return err_resp(StatusCode::NOT_FOUND, "MCP server not found");
    }
    {
        let mut guard = state.secrets.write().await;
        guard.retain(|k, _| {
            !k.starts_with(&format!("{}{id}__", crate::mcp_skills::ENV_SECRET_PREFIX))
                && !k.starts_with(&format!("{}{id}__", crate::mcp_skills::HDR_SECRET_PREFIX))
        });
    }
    if let Err(e) = save_mcp_servers(&state, &servers).await {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let sync = sync_mcp(&state, &servers).await;
    let mut out = mcp_public(&state, &servers).await;
    out["sync"] = json!(sync);
    Json(out).into_response()
}

async fn test_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let servers = load_mcp_servers(&state).await;
    let Some(server) = servers.iter().find(|s| s.id == id) else {
        return err_resp(StatusCode::NOT_FOUND, "MCP server not found");
    };
    let secrets = state.secrets_snapshot().await;
    let env_values: HashMap<String, String> = server
        .env_names
        .iter()
        .filter_map(|n| {
            secrets
                .get(&crate::mcp_skills::env_secret_key(&server.id, n))
                .map(|v| (n.clone(), v.clone()))
        })
        .collect();
    let header_values: HashMap<String, String> = server
        .header_names
        .iter()
        .filter_map(|n| {
            secrets
                .get(&crate::mcp_skills::hdr_secret_key(&server.id, n))
                .map(|v| (n.clone(), v.clone()))
        })
        .collect();
    let _ = crate::mcp_skills::write_mcp_preset_wrappers(&state.prefix_dir);
    let result = crate::mcp_skills::test_mcp_server(
        server,
        &env_values,
        &header_values,
        &state.home_dir(),
        &state.prefix_dir,
    )
    .await;
    Json(json!(result)).into_response()
}

async fn list_skills_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    Json(json!({
        "skills": crate::mcp_skills::list_skills(&state.home_dir()),
        "engines": crate::mcp_skills::ENGINE_SUPPORT,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct SkillInstallBody {
    /// "github" | "zip" | "folder"
    source_type: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    path: String,
    /// Base64 zip contents for source_type=zip.
    #[serde(default)]
    zip_base64: String,
    #[serde(default)]
    name: String,
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Result<u32, String> {
        match c {
            b'A'..=b'Z' => Ok((c - b'A') as u32),
            b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
            b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("invalid base64".to_string()),
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks(4) {
        if chunk.len() < 2 {
            return Err("invalid base64".into());
        }
        let pad = chunk.iter().filter(|b| **b == b'=').count();
        let mut acc: u32 = 0;
        for (i, b) in chunk.iter().enumerate() {
            let v = if *b == b'=' { 0 } else { val(*b)? };
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if pad < 2 && chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 && chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

async fn restore_bundled_skills_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let home = state.home_dir();
    let restored = crate::mcp_skills::restore_bundled_skills(&home);
    for skill in crate::mcp_skills::list_skills(&home) {
        let _ = crate::mcp_skills::spread_skill(&home, &skill.name, skill.enabled);
    }
    Json(json!({
        "restored": restored,
        "skills": crate::mcp_skills::list_skills(&home),
        "engines": crate::mcp_skills::ENGINE_SUPPORT,
    }))
    .into_response()
}

async fn install_skill_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(body): Json<SkillInstallBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let home = state.home_dir();
    let name_override = if body.name.trim().is_empty() {
        None
    } else {
        Some(body.name.trim())
    };
    let outcome = match body.source_type.as_str() {
        "github" => {
            crate::mcp_skills::install_skill_from_github(&home, body.url.trim(), name_override)
                .await
        }
        "zip" => match base64_decode(&body.zip_base64) {
            Ok(bytes) => crate::mcp_skills::install_skill_from_zip(&home, &bytes, name_override),
            Err(e) => Err(e),
        },
        "folder" => crate::mcp_skills::install_skill_from_folder(
            &home,
            &PathBuf::from(body.path.trim()),
            name_override,
        ),
        other => Err(format!("unknown source_type {other}")),
    };
    match outcome {
        Ok(outcome) => {
            let metas = outcome.installed;
            let spread: Vec<_> = metas
                .iter()
                .flat_map(|m| crate::mcp_skills::spread_skill(&home, &m.name, true))
                .collect();
            Json(json!({
                "installed": metas,
                "skipped": outcome.skipped,
                "skill": metas.first(),
                "spread": spread,
                "skills": crate::mcp_skills::list_skills(&home),
                "engines": crate::mcp_skills::ENGINE_SUPPORT,
            }))
            .into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Debug, Deserialize)]
struct SkillToggleBody {
    enabled: bool,
}

async fn toggle_skill_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<SkillToggleBody>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let home = state.home_dir();
    match crate::mcp_skills::set_skill_enabled(&home, &name, body.enabled) {
        Ok(spread) => Json(json!({
            "spread": spread,
            "skills": crate::mcp_skills::list_skills(&home),
            "engines": crate::mcp_skills::ENGINE_SUPPORT,
        }))
        .into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn delete_skill_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers, q.token.as_deref()) {
        return r;
    }
    let home = state.home_dir();
    match crate::mcp_skills::delete_skill(&home, &name) {
        Ok(spread) => Json(json!({
            "spread": spread,
            "skills": crate::mcp_skills::list_skills(&home),
            "engines": crate::mcp_skills::ENGINE_SUPPORT,
        }))
        .into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
