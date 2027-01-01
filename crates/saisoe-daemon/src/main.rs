use anyhow::Result;
use saisoe_box::{
    bootstrap_prefix, cleanup_removed_hermes, cleanup_removed_muse, ensure_bash_shim,
    parse_target_pkg, refresh_all_engine_wrappers, refresh_claude_native_wrapper,
    refresh_codex_native_wrapper, write_saisoe_shell_launcher, DEFAULT_SAISOE_PKG,
};
use saisoe_core::{DbHandle, SessionStatus};
use saisoe_daemon::claude_terminal;
use saisoe_daemon::state::KNOWN_SECRET_KEYS;
use saisoe_daemon::{build_router, AppState, AuthState, WsBroadcast};
use saisoe_pty::PtyManager;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let mut host = "127.0.0.1".to_string();
    let mut port: u16 = 45207;
    let mut data_dir = PathBuf::from("./saisoe-data");
    let mut prefix_dir: Option<PathBuf> = None;
    let mut web_dir = PathBuf::from("./web/dist");
    let mut token_file: Option<PathBuf> = None;
    let mut pkg_id_str: Option<String> = std::env::var("SAISOE_PKG_ID").ok();
    let mut max_workers: usize = 3;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                i += 1;
                if i < args.len() {
                    host = args[i].clone();
                }
            }
            "--port" => {
                i += 1;
                if i < args.len() {
                    port = args[i].parse().unwrap_or(45207);
                }
            }
            "--data-dir" => {
                i += 1;
                if i < args.len() {
                    data_dir = PathBuf::from(&args[i]);
                }
            }
            "--prefix-dir" => {
                i += 1;
                if i < args.len() {
                    prefix_dir = Some(PathBuf::from(&args[i]));
                }
            }
            "--web-dir" => {
                i += 1;
                if i < args.len() {
                    web_dir = PathBuf::from(&args[i]);
                }
            }
            "--token-file" => {
                i += 1;
                if i < args.len() {
                    token_file = Some(PathBuf::from(&args[i]));
                }
            }
            "--pkg-id" => {
                i += 1;
                if i < args.len() {
                    pkg_id_str = Some(args[i].clone());
                }
            }
            "--max-workers" => {
                i += 1;
                if i < args.len() {
                    max_workers = args[i].parse().unwrap_or(3);
                }
            }
            _ => {}
        }
        i += 1;
    }

    let target_pkg = pkg_id_str
        .as_deref()
        .and_then(|s| parse_target_pkg(s).ok())
        .unwrap_or_else(|| DEFAULT_SAISOE_PKG.to_string());

    std::fs::create_dir_all(&data_dir)?;
    let prefix_dir = prefix_dir
        .or_else(|| std::env::var("PREFIX").ok().map(PathBuf::from))
        .unwrap_or_else(|| data_dir.join("usr"));
    let _ = bootstrap_prefix(&prefix_dir, &target_pkg);
    // Engines spawn $PREFIX/bin/bash directly, ignoring SHELL, and the real
    // bash ELF cannot load without LD_LIBRARY_PATH=$PREFIX/lib. Make
    // bin/bash itself the shim (real ELF moves to bin/bash.real) so every
    // spawn path works without relying on environment variables.
    match ensure_bash_shim(&prefix_dir) {
        Ok(true) => {}
        Ok(false) => tracing::warn!("bin/bash is not the SaIsoE shim; leaving it as found"),
        Err(e) => tracing::warn!("could not install the bin/bash shim: {e:#}"),
    }
    // Heal existing installs: engine Bash tools spawn $SHELL directly, and
    // the glibc wrappers unset LD_LIBRARY_PATH, so $PREFIX/bin/bash cannot
    // load. The launcher (system sh) restores it before exec'ing bash.
    if let Err(e) = write_saisoe_shell_launcher(&prefix_dir) {
        tracing::warn!("could not write the saisoe-shell launcher: {e:#}");
    }
    if let Err(e) = refresh_claude_native_wrapper(&prefix_dir, &target_pkg) {
        tracing::warn!("could not refresh the Claude Code launcher: {e:#}");
    }
    if let Err(e) = refresh_codex_native_wrapper(&prefix_dir, &target_pkg) {
        tracing::warn!("could not refresh the Codex launcher: {e:#}");
    }
    let refreshed = refresh_all_engine_wrappers(&prefix_dir, &target_pkg);
    if refreshed > 0 {
        tracing::info!("refreshed {refreshed} engine launcher(s)");
    }
    let hermes_cleaned = cleanup_removed_hermes(&prefix_dir);
    if hermes_cleaned > 0 {
        tracing::info!(
            "removed Hermes Agent artifact ({hermes_cleaned} path(s)); engine removed"
        );
    }
    let muse_cleaned = cleanup_removed_muse(&prefix_dir);
    if muse_cleaned > 0 {
        tracing::info!("removed Muse Code artifact ({muse_cleaned} path(s)); engine removed in v1.4.21");
    }

    let db = DbHandle::open(&data_dir.join("saisoe.db"))?;
    if let Ok(Some(saved_cap)) = db.get_setting("max_workers".into()).await {
        if let Ok(v) = saved_cap.parse::<usize>() {
            max_workers = v.clamp(1, 10);
        }
    }

    let env_token = std::env::var("SAISOE_HOST_TOKEN").ok();
    let has_env_token = env_token.is_some();
    // Child processes inherit the environment, and agents must not see the host token.
    std::env::remove_var("SAISOE_HOST_TOKEN");
    remove_stale_mcp_configs(&prefix_dir.join("tmp"));
    let auth = AuthState::load_or_generate(token_file.as_deref(), env_token, host.clone())?;
    let daemon_url = format!("http://{host}:{port}");
    let saisoe_ctl_path = find_saisoe_ctl(&prefix_dir);

    let pty = PtyManager::new();
    let state = AppState::new(
        db.clone(),
        pty.clone(),
        auth,
        data_dir.clone(),
        prefix_dir.clone(),
        web_dir.clone(),
        target_pkg,
        daemon_url.clone(),
        saisoe_ctl_path,
        max_workers,
    );
    // The state now holds the saved API keys. Drop them here so that engines, installers
    // and other child processes do not all inherit them.
    for key in KNOWN_SECRET_KEYS {
        std::env::remove_var(key);
    }
    // Same for MCP env/header values now held in state.
    for (key, _) in std::env::vars().collect::<Vec<_>>() {
        if key.starts_with(saisoe_daemon::mcp_skills::ENV_SECRET_PREFIX)
            || key.starts_with(saisoe_daemon::mcp_skills::HDR_SECRET_PREFIX)
        {
            std::env::remove_var(key);
        }
    }

    // Refresh 9router engine configs from the saved preset (fresh prefix,
    // app update). Results never contain the key.
    for applied in saisoe_daemon::api::apply_nine_router_configs(&state).await {
        if !applied.ok {
            tracing::warn!(
                "9router preset: {} config not applied: {}",
                applied.engine,
                applied.detail
            );
        }
    }
    // Re-sync shared MCP servers + skills into engine configs/folders.
    saisoe_daemon::api::refresh_mcp_and_skills(&state).await;
    // Built-in 9router auto-start (opt-in, Settings -> Models).
    let autostart = db
        .get_setting(saisoe_daemon::nine_router_service::SETTING_AUTOSTART.into())
        .await
        .ok()
        .flatten()
        .is_some_and(|v| v == "1");
    if autostart
        && saisoe_daemon::nine_router_service::is_installed(&prefix_dir)
    {
        let svc = state.nine_router_service.clone();
        let prefix = prefix_dir.clone();
        tokio::spawn(async move {
            if let Err(e) = saisoe_daemon::nine_router_service::start(&svc, &prefix).await {
                tracing::warn!("built-in 9router auto-start failed: {e}");
            }
        });
    }
    // GitHub connector: credential helper reads GH_TOKEN from session
    // env; .gitconfig only gains the helper path, never the token.
    saisoe_daemon::connectors::ensure_git_credential_helper(&prefix_dir, &state.home_dir());
    // The daemon itself spawns prefix git (worktrees, GitHub tab):
    // pin git config to prefix/home, never the compiled-in Termux
    // system gitconfig (unreachable from this app).
    for (k, v) in saisoe_box::git_env(&prefix_dir) {
        std::env::set_var(k, v);
    }
    // Same for OpenSSL/CA bundle: git-remote-https reads GIT_SSL_CAINFO,
    // not SSL_CERT_FILE, and its compiled-in bundle is Termux's.
    for (k, v) in saisoe_box::openssl_env(&prefix_dir) {
        std::env::set_var(k, v);
    }

    // Wire OSC 7501 status updates from PTY sessions back into SQLite + WebSocket feed.
    let state_for_pty = state.clone();
    let rt_handle = tokio::runtime::Handle::current();
    pty.set_status_callback(Arc::new(move |pty_id, status| {
        let st = state_for_pty.clone();
        rt_handle.spawn(async move {
            if let Ok(sessions) = st.db.list_sessions(None).await {
                if let Some(sess) = sessions
                    .into_iter()
                    .find(|s| s.pty_id.as_deref() == Some(&pty_id))
                {
                    let unread = matches!(
                        status,
                        SessionStatus::Blocked | SessionStatus::Done | SessionStatus::Error
                    );
                    let _ = st
                        .db
                        .update_session_status(sess.id.clone(), status, Some(unread))
                        .await;
                    if let Ok(Some(updated)) = st.db.get_session(sess.id).await {
                        st.emit(WsBroadcast::SessionUpdated { session: updated });
                    }
                }
            }
        });
    }));

    let addr = format!("{host}:{port}");
    tracing::info!(
        "saisoe-daemon listening on http://{addr} (data={}, web={})",
        data_dir.display(),
        web_dir.display()
    );
    if token_file.is_none() && !has_env_token {
        tracing::info!("SAISOE_HOST_TOKEN generated (ephemeral session)");
    }

    // Terminals closed with the previous daemon, for example by an app update.
    let state_for_terminals = state.clone();
    tokio::spawn(async move {
        for session in state_for_terminals
            .db
            .list_sessions(None)
            .await
            .unwrap_or_default()
        {
            if let Err(e) = claude_terminal::sync(&state_for_terminals, &session.id).await {
                tracing::warn!(
                    "could not read the Claude terminal of {}: {e:#}",
                    session.id
                );
            }
        }
    });

    // Periodically reap idle ACP stdio processes to prevent Android LMK pressure.
    let acp_reaper = state.acp.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            let reaped = acp_reaper.reap_idle().await;
            if reaped > 0 {
                tracing::info!("reaped {reaped} idle ACP session process(es)");
            }
        }
    });

    // Optional structured IPC channel for SaisoeService.java (smart WakeLock & native notifications).
    if std::env::var("SAISOE_ANDROID_IPC").as_deref() == Ok("1") {
        let ipc_state = state.clone();
        tokio::spawn(async move {
            use std::io::Write;
            let mut rx = ipc_state.event_tx.subscribe();
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
            let emit_line = |val: serde_json::Value| {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "__SAISOE_IPC__ {val}");
                let _ = out.flush();
            };

            let mut last_working: Option<(bool, usize, usize)> = None;
            let check_activity = |st: &AppState, last: &mut Option<(bool, usize, usize)>| {
                let active_workers = st.active_turn_count();
                let active_ptys = st.pty.active_count();
                let working = active_workers > 0 || active_ptys > 0;
                let cur = (working, active_workers, active_ptys);
                if *last != Some(cur) {
                    *last = Some(cur);
                    emit_line(serde_json::json!({
                        "type": "activity",
                        "working": working,
                        "active_workers": active_workers,
                        "active_ptys": active_ptys,
                    }));
                }
            };

            check_activity(&ipc_state, &mut last_working);
            loop {
                tokio::select! {
                    ev = rx.recv() => {
                        match ev {
                            Ok(WsBroadcast::ApprovalCreated { approval }) => {
                                emit_line(serde_json::json!({
                                    "type": "approval",
                                    "id": approval.id,
                                    "session_id": approval.session_id,
                                    "tool_name": approval.tool_name,
                                    "summary": approval.summary,
                                }));
                            }
                            Ok(WsBroadcast::BrowserCommand { id, action }) => {
                                emit_line(serde_json::json!({
                                    "type": "browser_command",
                                    "id": id,
                                    "action": action,
                                }));
                            }
                            Ok(WsBroadcast::ApprovalResolved { approval }) => {
                                emit_line(serde_json::json!({
                                    "type": "approval_resolved",
                                    "id": approval.id,
                                }));
                            }
                            Ok(WsBroadcast::SessionUpdated { session }) => {
                                check_activity(&ipc_state, &mut last_working);
                                if session.unread && matches!(
                                    session.status,
                                    SessionStatus::Done | SessionStatus::Error | SessionStatus::Blocked
                                ) {
                                    emit_line(serde_json::json!({
                                        "type": "session_attention",
                                        "session_id": session.id,
                                        "title": session.title,
                                        "status": session.status.as_str(),
                                    }));
                                }
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                check_activity(&ipc_state, &mut last_working);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = tick.tick() => {
                        check_activity(&ipc_state, &mut last_working);
                    }
                }
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let shutdown_state = state.clone();
    let app = build_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    shutdown_state.pty.kill_all();
    shutdown_state.acp.close_all().await;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Agents killed together with the daemon leave their MCP config, and its token, behind.
fn remove_stale_mcp_configs(tmp_dir: &Path) {
    for entry in std::fs::read_dir(tmp_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("saisoe-mcp-") && name.ends_with(".json") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn find_saisoe_ctl(prefix_dir: &std::path::Path) -> Option<PathBuf> {
    let candidates = [
        prefix_dir.join("bin/saisoe-ctl"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("saisoe-ctl")))
            .unwrap_or_default(),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("libsaisoe_ctl.so")))
            .unwrap_or_default(),
    ];
    candidates
        .into_iter()
        .find(|p| !p.as_os_str().is_empty() && p.exists())
}
