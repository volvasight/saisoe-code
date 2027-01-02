use crate::claude_terminal;
use crate::handoff::{
    context_packet, digest_session, files_modified_since, is_brief, original_request, shorten_strings,
    truncate_text, written_files,
};
use crate::state::{
    engine_secret_keys, terminal_agent_kind, terminal_secret_keys, AppState, WsBroadcast,
    TERMINAL_SECRET_KEYS,
};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use chrono::Utc;
use saisoe_agents::acp::{resolve_executable, split_command};
use saisoe_agents::bridge::{
    build_bridge_launch_with_cwd, build_native_agy_launch, build_native_codex_launch,
    build_native_glibc_claude_launch, build_native_opencode_launch,
    write_bridge_handoff_file,
};
use saisoe_agents::claude_cli::{self, ClaudeCliOptions};
use saisoe_agents::codex_cli::{self, CodexCliOptions};
use saisoe_agents::direct_llm::run_direct_llm_turn;
use saisoe_agents::{
    build_handoff_context_packet, AcpSessionInfo, AgentStreamEvent, AgentTurnRequest, HistoryTurn,
    ToolExecutionResult, ToolExecutor,
};
use saisoe_core::{
    board, git, AgentKind, ApprovalItem, BridgeKind, CanonicalEvent, CanonicalEventKind,
    HandoffPacket, InterAgentMessage, Session, SessionStatus, Worktree,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;
use walkdir::WalkDir;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SpawnWorkerRequest {
    pub title: String,
    #[serde(default)]
    pub agent_kind: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default = "default_true")]
    pub create_worktree: bool,
    #[serde(default)]
    pub task_prompt: String,
    #[serde(default)]
    pub auto_approve: Option<bool>,
    #[serde(default)]
    pub log_to_board: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HandoffRequest {
    pub target_agent_kind: String,
    #[serde(default)]
    pub target_provider: Option<String>,
    #[serde(default)]
    pub target_model: Option<String>,
    #[serde(default)]
    pub target_command: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// Taken from the session's original request when empty.
    #[serde(default)]
    pub goal: String,
    /// What the sender adds; a digest of the session history is always appended.
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub next_instructions: String,
    #[serde(default = "default_true")]
    pub include_diff: bool,
    #[serde(default)]
    pub create_worktree: bool,
    #[serde(default)]
    pub auto_approve: Option<bool>,
}

fn default_true() -> bool {
    true
}

/// Adds newly reported details to a recorded tool call. Returns whether anything changed.
fn merge_tool_call(event: &mut CanonicalEvent, new_name: String, new_args: Value) -> bool {
    let CanonicalEventKind::ToolCall { tool_name, args, .. } = &mut event.payload else {
        return false;
    };
    let before = (tool_name.clone(), args.clone());
    *tool_name = new_name;
    match (args.as_object_mut(), new_args) {
        (Some(args), Value::Object(new_args)) => args.extend(new_args),
        (None, new_args) if !new_args.is_null() => *args = new_args,
        _ => {}
    }
    before != (tool_name.clone(), args.clone())
}

/// What an agent sees of another session: long tool input and output is shortened so that
/// reading a session does not use up the reader's context.
pub async fn read_session_for_agent(
    state: &AppState,
    session_id: &str,
    limit: usize,
    messages_only: bool,
    max_tool_chars: usize,
) -> Result<Vec<CanonicalEvent>> {
    sync_claude_terminal(state, session_id).await;
    let mut events = if messages_only {
        state.db.list_messages(session_id.to_string(), limit).await?
    } else {
        state.db.list_events(session_id.to_string(), limit).await?
    };
    for event in &mut events {
        match &mut event.payload {
            CanonicalEventKind::ToolCall { args, .. } => shorten_strings(args, max_tool_chars),
            CanonicalEventKind::ToolResult { output, .. } => truncate_text(output, max_tool_chars),
            _ => {}
        }
    }
    Ok(events)
}

/// A terminal that cannot be followed is still worth opening.
pub async fn claude_terminal_env(state: &AppState, session_id: &str) -> Vec<(String, String)> {
    claude_terminal::prepare(state, session_id).await.unwrap_or_else(|e| {
        tracing::warn!("cannot follow the Claude terminal of {session_id}: {e:#}");
        Vec::new()
    })
}

async fn sync_claude_terminal(state: &AppState, session_id: &str) {
    if let Err(e) = claude_terminal::sync(state, session_id).await {
        tracing::warn!("could not read the Claude terminal of {session_id}: {e:#}");
    }
}

pub async fn append_and_emit(
    state: &AppState,
    session_id: &str,
    payload: CanonicalEventKind,
) -> Result<()> {
    let ev = state.db.append_event(session_id.to_string(), payload).await?;
    state.emit(WsBroadcast::EventAppended { event: ev });
    Ok(())
}

pub async fn set_session_status(
    state: &AppState,
    session_id: &str,
    status: SessionStatus,
    unread: Option<bool>,
) -> Result<()> {
    state
        .db
        .update_session_status(session_id.to_string(), status, unread)
        .await?;
    if let Some(session) = state.db.get_session(session_id.to_string()).await? {
        state.emit(WsBroadcast::SessionUpdated { session });
    }
    Ok(())
}

pub const REMOVED_ENGINE_MSG: &str =
    "This session's engine was removed from SaIsoE Code, so it can no longer run. Start a new session with Claude Code, Codex, AGY, or OpenCode.";

pub const AGENT_BUSY_IN_CHAT: &str =
    "The agent is still working in chat. Stop the turn or wait for it to finish before opening it in the terminal.";

/// An agent that must ask for approval cannot start another one that does not.
pub async fn clamp_auto_approve(
    state: &AppState,
    caller_session_id: &str,
    requested: Option<bool>,
) -> Option<bool> {
    match state.db.get_session(caller_session_id.to_string()).await {
        Ok(Some(caller)) if caller.auto_approve => requested,
        _ => Some(false),
    }
}

/// Command name of the agent TUI that shares its conversation with this session's chat.
pub fn session_tui_command(kind: &AgentKind) -> Option<&'static str> {
    match kind {
        AgentKind::ClaudeBridge => Some("claude"),
        AgentKind::OpenCodeAcp => Some("opencode"),
        AgentKind::AgyCli => Some("agy"),
        AgentKind::CodexCli => Some("codex"),
        _ => None,
    }
}

pub async fn is_native_claude_session(state: &AppState, session: &Session) -> bool {
    if session.agent_kind != AgentKind::ClaudeBridge {
        return false;
    }
    if claude_cli::is_native_claude_command(session.command.as_deref()) {
        return true;
    }
    if let Some(cmd_ref) = session.command.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(Some(cfg)) = state.db.get_bridge(cmd_ref.to_string()).await {
            return matches!(cfg.kind, BridgeKind::NativeGlibcClaude);
        }
    }
    false
}

pub async fn start_turn(
    state: AppState,
    session_id: String,
    prompt: String,
    record_user_msg: bool,
) -> Result<()> {
    let session = state
        .db
        .get_session(session_id.clone())
        .await?
        .ok_or_else(|| anyhow!("session {session_id} not found"))?;
    if session.agent_kind.is_removed() {
        return Err(anyhow!(REMOVED_ENGINE_MSG));
    }
    let worktree = state
        .db
        .get_worktree(session.worktree_id.clone())
        .await?
        .ok_or_else(|| anyhow!("worktree {} not found", session.worktree_id))?;
    let project = state
        .db
        .get_project(session.project_id.clone())
        .await?
        .ok_or_else(|| anyhow!("project {} not found", session.project_id))?;

    // What was said in the terminal comes before this message.
    let closed_terminal = state.close_agent_tuis(&session_id) > 0;
    sync_claude_terminal(&state, &session_id).await;

    if record_user_msg && !prompt.trim().is_empty() {
        append_and_emit(
            &state,
            &session_id,
            CanonicalEventKind::UserMessage {
                text: prompt.clone(),
            },
        )
        .await?;
    }

    let is_native_claude = is_native_claude_session(&state, &session).await;

    // Terminal-only or remote SSH/custom bridge sessions operate via live PTY.
    if matches!(session.agent_kind, AgentKind::PtyTerminal)
        || (session.agent_kind == AgentKind::ClaudeBridge && !is_native_claude)
    {
        set_session_status(&state, &session_id, SessionStatus::Working, Some(false)).await?;
        let pty_id = ensure_session_pty(&state, &session, &worktree).await?;
        if !prompt.trim().is_empty() {
            let line = format!("{}\r", prompt.trim_end());
            let _ = state.pty.write(&pty_id, line.as_bytes());
        }
        append_and_emit(
            &state,
            &session_id,
            CanonicalEventKind::SystemNotice {
                level: "info".into(),
                text: format!("Sent input to PTY `{pty_id}`."),
            },
        )
        .await?;
        set_session_status(&state, &session_id, SessionStatus::Idle, Some(false)).await?;
        return Ok(());
    }

    // Cancel any previous running turn on this session.
    state.cancel_session(&session_id);

    // Gather history (excluding the trailing user message we are sending now).
    let raw_events = state.db.list_events(session_id.clone(), 40).await?;
    let mut history: Vec<HistoryTurn> = Vec::new();
    for ev in raw_events {
        match ev.payload {
            CanonicalEventKind::UserMessage { text } => history.push(HistoryTurn {
                role: "user".into(),
                text,
            }),
            CanonicalEventKind::AssistantMessage { text, .. } => history.push(HistoryTurn {
                role: "assistant".into(),
                text,
            }),
            _ => {}
        }
    }
    if history
        .last()
        .is_some_and(|last| last.role == "user" && prompt.ends_with(&last.text))
    {
        history.pop();
    }
    if history.len() > 20 {
        history = history[history.len() - 20..].to_vec();
    }

    let req = build_agent_request(&state, &session, &worktree, &project, prompt, history).await;

    let (turn_id, cancel_rx) = state.runs.begin_turn(&session_id);
    if let Err(e) =
        set_session_status(&state, &session_id, SessionStatus::Working, Some(false)).await
    {
        state.runs.finish_turn(&session_id, turn_id);
        return Err(e);
    }

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AgentStreamEvent>();
    let executor: Arc<dyn ToolExecutor> = Arc::new(DaemonToolExecutor {
        state: state.clone(),
    });
    let state_for_stream = state.clone();
    let turn_start = Instant::now();
    let sid_for_stream = session_id.clone();
    let session_kind_for_stream = session.agent_kind.clone();

    let stream_task = tokio::spawn(async move {
        let mut text_buf = String::new();
        let mut think_buf = String::new();
        let mut final_status = SessionStatus::Done;
        // Tool calls without a result yet. ACP agents report a call again as its details
        // arrive, which updates the recorded event instead of adding another.
        let mut open_calls: HashMap<String, CanonicalEvent> = HashMap::new();

        while let Some(ev) = ev_rx.recv().await {
            match ev {
                AgentStreamEvent::SessionMeta {
                    external_session_id,
                    model,
                } => {
                    if let Some(ext_id) = external_session_id
                        .filter(|s| !s.trim().is_empty() && s.trim() != "default")
                    {
                        let key = session_kind_for_stream
                            .session_id_setting_prefix()
                            .map(|p| format!("{p}:{sid_for_stream}"))
                            .unwrap_or_default();
                        if !key.is_empty() {
                            let _ = state_for_stream.db.set_setting(key, ext_id).await;
                        }
                    }
                    // In offline mode the reported model is the forced
                    // GGUF route; persisting it would lose the model
                    // the session had before offline was switched on.
                    // Built-in AGY is the exception: it wins over
                    // offline routing for AGY, so its reported model
                    // is its real built-in label and may persist.
                    let secrets_now = state_for_stream.secrets_snapshot().await;
                    let offline_mode = crate::offline::routing_mode(&secrets_now) == "offline"
                        && !(session_kind_for_stream == AgentKind::AgyCli
                            && crate::nine_router::agy_builtin_from_secrets(&secrets_now));
                    if let Some(m) = model.filter(|s| !s.trim().is_empty() && !offline_mode) {
                        if let Ok(Some(cur)) =
                            state_for_stream.db.get_session(sid_for_stream.clone()).await
                        {
                            let should_sync = cur.model.trim().is_empty()
                                || (session_kind_for_stream.is_acp() && cur.model != m);
                            if should_sync {
                                let _ = state_for_stream
                                    .db
                                    .update_session_model(sid_for_stream.clone(), None, m)
                                    .await;
                                if let Ok(Some(updated)) =
                                    state_for_stream.db.get_session(sid_for_stream.clone()).await
                                {
                                    state_for_stream
                                        .emit(WsBroadcast::SessionUpdated { session: updated });
                                }
                            }
                        }
                    }
                }
                AgentStreamEvent::Text(chunk) => {
                    if !think_buf.trim().is_empty() {
                        let t = std::mem::take(&mut think_buf);
                        let _ = append_and_emit(
                            &state_for_stream,
                            &sid_for_stream,
                            CanonicalEventKind::Thinking { text: t },
                        )
                        .await;
                    } else {
                        think_buf.clear();
                    }
                    state_for_stream.emit(WsBroadcast::StreamDelta {
                        session_id: sid_for_stream.clone(),
                        kind: "text".into(),
                        delta: chunk.clone(),
                    });
                    text_buf.push_str(&chunk);
                    if text_buf.len() >= 65_536 {
                        let out = std::mem::take(&mut text_buf);
                        let _ = append_and_emit(
                            &state_for_stream,
                            &sid_for_stream,
                            CanonicalEventKind::AssistantMessage {
                                text: out,
                                route: assistant_route(&state_for_stream, turn_start),
                            },
                        )
                        .await;
                    }
                }
                AgentStreamEvent::Thinking(chunk) => {
                    state_for_stream.emit(WsBroadcast::StreamDelta {
                        session_id: sid_for_stream.clone(),
                        kind: "thinking".into(),
                        delta: chunk.clone(),
                    });
                    think_buf.push_str(&chunk);
                    if think_buf.len() >= 65_536 {
                        let out = std::mem::take(&mut think_buf);
                        let _ = append_and_emit(
                            &state_for_stream,
                            &sid_for_stream,
                            CanonicalEventKind::Thinking { text: out },
                        )
                        .await;
                    }
                }
                AgentStreamEvent::ToolCall {
                    call_id,
                    tool_name,
                    args,
                } => {
                    flush_buffers(&state_for_stream, &sid_for_stream, &mut think_buf, &mut text_buf, turn_start)
                        .await;
                    if let Some(event) = open_calls.get_mut(&call_id) {
                        if merge_tool_call(event, tool_name, args)
                            && state_for_stream.db.update_event(event.clone()).await.is_ok()
                        {
                            state_for_stream.emit(WsBroadcast::EventAppended {
                                event: event.clone(),
                            });
                        }
                        continue;
                    }
                    let payload = CanonicalEventKind::ToolCall {
                        call_id: call_id.clone(),
                        tool_name,
                        args,
                    };
                    let appended =
                        state_for_stream.db.append_event(sid_for_stream.clone(), payload).await;
                    if let Ok(event) = appended {
                        open_calls.insert(call_id, event.clone());
                        state_for_stream.emit(WsBroadcast::EventAppended { event });
                    }
                }
                AgentStreamEvent::ToolResult {
                    call_id,
                    tool_name,
                    output,
                    is_error,
                } => {
                    open_calls.remove(&call_id);
                    let _ = append_and_emit(
                        &state_for_stream,
                        &sid_for_stream,
                        CanonicalEventKind::ToolResult {
                            call_id,
                            tool_name,
                            output,
                            is_error,
                        },
                    )
                    .await;
                }
                AgentStreamEvent::Status(st) => {
                    if st.is_terminal_state() {
                        flush_buffers(
                            &state_for_stream,
                            &sid_for_stream,
                            &mut think_buf,
                            &mut text_buf,
                            turn_start,
                        )
                        .await;
                    }
                    let _ = set_session_status(&state_for_stream, &sid_for_stream, st, None).await;
                }
                AgentStreamEvent::Notice { level, text } => {
                    flush_buffers(&state_for_stream, &sid_for_stream, &mut think_buf, &mut text_buf, turn_start)
                        .await;
                    let _ = append_and_emit(
                        &state_for_stream,
                        &sid_for_stream,
                        CanonicalEventKind::SystemNotice { level, text },
                    )
                    .await;
                }
                AgentStreamEvent::Error(err) => {
                    flush_buffers(&state_for_stream, &sid_for_stream, &mut think_buf, &mut text_buf, turn_start)
                        .await;
                    final_status = SessionStatus::Error;
                    let _ = append_and_emit(
                        &state_for_stream,
                        &sid_for_stream,
                        CanonicalEventKind::SystemNotice {
                            level: "error".into(),
                            text: err,
                        },
                    )
                    .await;
                }
                AgentStreamEvent::Finished => {
                    flush_buffers(&state_for_stream, &sid_for_stream, &mut think_buf, &mut text_buf, turn_start)
                        .await;
                }
            }
        }
        flush_buffers(&state_for_stream, &sid_for_stream, &mut think_buf, &mut text_buf, turn_start).await;
        final_status
    });

    let agent_kind = session.agent_kind.clone();
    let auto_approve = session.auto_approve;
    let state_done = state.clone();
    let sid_done = session_id.clone();

    tokio::spawn(async move {
        // Wait for the previous agent process to exit before resuming its conversation.
        let _run = state_done.runs.lock_for(&sid_done).lock_owned().await;
        if state_done.close_agent_tuis(&sid_done) > 0 || closed_terminal {
            let _ = ev_tx.send(AgentStreamEvent::Notice {
                level: "info".into(),
                text: "Closed the agent terminal because this chat is now driving the session."
                    .into(),
            });
        }

        let run_res = match agent_kind {
            _ if *cancel_rx.borrow() => Ok(()),
            k if k.is_acp() => {
                state_done
                    .acp
                    .run_prompt(&req, ev_tx.clone(), executor, cancel_rx.clone())
                    .await
            }
            AgentKind::RemovedCli => Err(anyhow!(REMOVED_ENGINE_MSG)),
            AgentKind::CodexCli => {
                let stored_sid = state_done
                    .db
                    .get_setting(format!("codex_sid:{sid_done}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| {
                        let t = s.trim();
                        !t.is_empty() && t != "default"
                    });
                let sandbox_mode = match state_done
                    .db
                    .get_setting(format!("codex_sandbox:{sid_done}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(v) => v,
                    None => {
                        let profile = state_done
                            .db
                            .get_setting(crate::state::SETTING_PERMISSION_PROFILE.into())
                            .await
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        crate::state::default_codex_sandbox_for_profile(&profile, auto_approve)
                            .into()
                    }
                };
                let reasoning_effort = state_done
                    .db
                    .get_setting(format!("codex_effort:{sid_done}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty());
                let opts = CodexCliOptions {
                    resume_session_id: stored_sid.clone(),
                    sandbox_mode: sandbox_mode.clone(),
                    reasoning_effort: reasoning_effort.clone(),
                };
                match codex_cli::run_codex_cli_turn(&req, opts, ev_tx.clone(), cancel_rx.clone())
                    .await
                {
                    Ok(outcome) if outcome.resume_not_found && stored_sid.is_some() => {
                        let _ = state_done
                            .db
                            .set_setting(format!("codex_sid:{sid_done}"), String::new())
                            .await;
                        let retry_opts = CodexCliOptions {
                            resume_session_id: None,
                            sandbox_mode,
                            reasoning_effort,
                        };
                        match codex_cli::run_codex_cli_turn(
                            &req,
                            retry_opts,
                            ev_tx.clone(),
                            cancel_rx.clone(),
                        )
                        .await
                        {
                            Ok(o2) => {
                                if let Some(ext) = o2.external_session_id {
                                    let _ = state_done
                                        .db
                                        .set_setting(format!("codex_sid:{sid_done}"), ext)
                                        .await;
                                }
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    }
                    Ok(outcome) => {
                        if let Some(ext) = outcome.external_session_id {
                            let _ = state_done
                                .db
                                .set_setting(format!("codex_sid:{sid_done}"), ext)
                                .await;
                        }
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            AgentKind::DirectLlm => {
                run_direct_llm_turn(&req, ev_tx.clone(), executor, cancel_rx.clone()).await
            }
            AgentKind::ClaudeBridge if is_native_claude => {
                let stored_sid = state_done
                    .db
                    .get_setting(format!("claude_sid:{sid_done}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty());
                let perm_mode = match state_done
                    .db
                    .get_setting(format!("claude_mode:{sid_done}"))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(v) => v,
                    None => {
                        let profile = state_done
                            .db
                            .get_setting(crate::state::SETTING_PERMISSION_PROFILE.into())
                            .await
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        crate::state::default_claude_mode_for_profile(&profile, auto_approve).into()
                    }
                };
                let opts = ClaudeCliOptions {
                    resume_session_id: stored_sid.clone(),
                    permission_mode: perm_mode.clone(),
                };
                match claude_cli::run_claude_cli_turn(&req, opts, ev_tx.clone(), cancel_rx.clone())
                    .await
                {
                    Ok(outcome) if outcome.resume_not_found && stored_sid.is_some() => {
                        let _ = state_done
                            .db
                            .set_setting(format!("claude_sid:{sid_done}"), String::new())
                            .await;
                        let retry_opts = ClaudeCliOptions {
                            resume_session_id: None,
                            permission_mode: perm_mode,
                        };
                        match claude_cli::run_claude_cli_turn(
                            &req,
                            retry_opts,
                            ev_tx.clone(),
                            cancel_rx.clone(),
                        )
                        .await
                        {
                            Ok(o2) => {
                                if let Some(ext) = o2.external_session_id {
                                    let _ = state_done
                                        .db
                                        .set_setting(format!("claude_sid:{sid_done}"), ext)
                                        .await;
                                }
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    }
                    Ok(outcome) => {
                        if let Some(ext) = outcome.external_session_id {
                            let _ = state_done
                                .db
                                .set_setting(format!("claude_sid:{sid_done}"), ext)
                                .await;
                        }
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            _ => Ok(()),
        };

        if let Err(e) = &run_res {
            let _ = ev_tx.send(AgentStreamEvent::Error(format!("{e:#}")));
        }
        drop(ev_tx);

        let mut status = stream_task.await.unwrap_or(SessionStatus::Error);
        if *cancel_rx.borrow() {
            status = SessionStatus::Idle;
        } else if run_res.is_err() {
            status = SessionStatus::Error;
        }

        if state_done.runs.finish_turn(&sid_done, turn_id) {
            let _ = set_session_status(&state_done, &sid_done, status, Some(true)).await;
        }
    });

    Ok(())
}

/// `"offline"` when the daemon proxy was answered only by the local
/// GGUF model during this turn, else `None` (no badge). Route name
/// only; see AppState::offline_route_since.
fn assistant_route(state: &AppState, turn_start: Instant) -> Option<String> {
    state
        .offline_route_since(turn_start)
        .then(|| "offline".to_string())
}

async fn flush_buffers(
    state: &AppState,
    session_id: &str,
    think_buf: &mut String,
    text_buf: &mut String,
    turn_start: Instant,
) {
    if !think_buf.trim().is_empty() {
        let t = std::mem::take(think_buf);
        let _ = append_and_emit(state, session_id, CanonicalEventKind::Thinking { text: t }).await;
    } else {
        think_buf.clear();
    }
    if !text_buf.trim().is_empty() {
        let t = std::mem::take(text_buf);
        let _ = append_and_emit(
            state,
            session_id,
            CanonicalEventKind::AssistantMessage {
                text: t,
                route: assistant_route(state, turn_start),
            },
        )
        .await;
    } else {
        text_buf.clear();
    }
}

pub async fn ensure_session_pty(
    state: &AppState,
    session: &Session,
    worktree: &Worktree,
) -> Result<String> {
    if session.agent_kind.is_removed() {
        return Err(anyhow!(REMOVED_ENGINE_MSG));
    }
    if let Some(existing) = &session.pty_id {
        if let Ok(info) = state.pty.info(existing) {
            if info.alive {
                return Ok(existing.clone());
            }
            let _ = state.pty.kill(existing);
        }
    }

    let pty_id = format!("pty-{}", &session.id[..session.id.len().min(8)]);
    let command = session.command.as_deref().unwrap_or_default().trim();
    let is_claude = session.agent_kind == AgentKind::ClaudeBridge
        && (command.is_empty() || is_native_claude_session(state, session).await);
    let secret_keys = if is_claude {
        engine_secret_keys(&session.agent_kind)
    } else {
        terminal_secret_keys(command)
    };
    let term_kind = if is_claude {
        Some(AgentKind::ClaudeBridge)
    } else {
        terminal_agent_kind(command)
    };
    let env = state
        .child_env(Some(&session.id), secret_keys, term_kind.as_ref())
        .await;
    let wt_path = Path::new(&worktree.path);
    let resume_sid = state
        .db
        .get_setting(format!("claude_sid:{}", session.id))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());

    let (raw_bin, args) = match session.agent_kind {
        AgentKind::ClaudeBridge => {
            if let Some(cmd_ref) = session.command.as_deref().filter(|s| !s.trim().is_empty()) {
                if claude_cli::is_native_claude_command(Some(cmd_ref)) {
                    let sub = cmd_ref
                        .strip_prefix("native_glibc:")
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("claude");
                    build_native_glibc_claude_launch(
                        &state.prefix_dir,
                        sub,
                        resume_sid.as_deref(),
                    )
                } else if let Some(cfg) = state.db.get_bridge(cmd_ref.to_string()).await? {
                    if matches!(cfg.kind, BridgeKind::NativeGlibcClaude) {
                        build_native_glibc_claude_launch(
                            &state.prefix_dir,
                            &cfg.command,
                            resume_sid.as_deref(),
                        )
                    } else {
                        build_bridge_launch_with_cwd(&cfg, Some(wt_path))
                    }
                } else {
                    let parts = split_command(cmd_ref);
                    if parts.is_empty() {
                        ("sh".to_string(), vec![])
                    } else {
                        (parts[0].clone(), parts[1..].to_vec())
                    }
                }
            } else {
                build_native_glibc_claude_launch(&state.prefix_dir, "claude", resume_sid.as_deref())
            }
        }
        _ => {
            if let Some(cmd) = session.command.as_deref().filter(|s| !s.trim().is_empty()) {
                let parts = split_command(cmd);
                if parts.is_empty() {
                    (default_shell(&state.prefix_dir), vec![])
                } else {
                    (parts[0].clone(), parts[1..].to_vec())
                }
            } else {
                (default_shell(&state.prefix_dir), vec![])
            }
        }
    };

    let bin = if raw_bin == "sh" {
        default_shell(&state.prefix_dir)
    } else {
        let resolved_bin = resolve_executable(&raw_bin, Some(&state.prefix_dir), &env);
        resolved_bin.to_string_lossy().to_string()
    };

    state
        .pty
        .spawn(
            pty_id.clone(),
            &bin,
            &args,
            wt_path,
            &env,
            32,
            100,
        )?;
    state
        .db
        .update_session_pty(session.id.clone(), Some(pty_id.clone()))
        .await?;
    if let Some(updated) = state.db.get_session(session.id.clone()).await? {
        state.emit(WsBroadcast::SessionUpdated { session: updated });
    }
    Ok(pty_id)
}

pub async fn attach_session_tui(state: &AppState, session_id: &str) -> Result<(String, bool)> {
    let session = state
        .db
        .get_session(session_id.to_string())
        .await?
        .ok_or_else(|| anyhow!("session {session_id} not found"))?;
    if session.agent_kind.is_removed() {
        return Err(anyhow!(REMOVED_ENGINE_MSG));
    }
    let worktree = state
        .db
        .get_worktree(session.worktree_id.clone())
        .await?
        .ok_or_else(|| anyhow!("worktree not found"))?;

    if let Some(existing) = &session.pty_id {
        if let Ok(info) = state.pty.info(existing) {
            if info.alive {
                return Ok((existing.clone(), true));
            }
            let _ = state.pty.kill(existing);
        }
    }

    let is_agent_tui = !matches!(
        session.agent_kind,
        AgentKind::PtyTerminal | AgentKind::DirectLlm | AgentKind::GenericAcp
    );
    let _run = if is_agent_tui {
        let guard = state
            .runs
            .lock_for_terminal(&session.id)
            .await
            .ok_or_else(|| anyhow!(AGENT_BUSY_IN_CHAT))?;
        state.close_agent_tuis(&session.id);
        Some(guard)
    } else {
        None
    };

    let (raw_bin, args) = match session.agent_kind {
        AgentKind::OpenCodeAcp => {
            // Release idle ACP child before launching TUI so OpenCode SQLite state is not contested.
            state.acp.close_session(&session.id).await;
            let resume_sid = state
                .db
                .get_setting(format!("opencode_sid:{}", session.id))
                .await
                .ok()
                .flatten()
                .filter(|s| {
                    let t = s.trim();
                    !t.is_empty() && t != "default"
                });
            build_native_opencode_launch(&state.prefix_dir, resume_sid.as_deref())
        }
        AgentKind::AgyCli => {
            state.acp.close_session(&session.id).await;
            let resume_sid = state
                .db
                .get_setting(format!("agy_sid:{}", session.id))
                .await
                .ok()
                .flatten()
                .filter(|s| {
                    let t = s.trim();
                    !t.is_empty() && t != "default"
                });
            build_native_agy_launch(&state.prefix_dir, resume_sid.as_deref())
        }
        AgentKind::CodexCli => {
            let resume_sid = state
                .db
                .get_setting(format!("codex_sid:{}", session.id))
                .await
                .ok()
                .flatten()
                .filter(|s| {
                    let t = s.trim();
                    !t.is_empty() && t != "default"
                });
            build_native_codex_launch(&state.prefix_dir, resume_sid.as_deref())
        }
        AgentKind::RemovedCli => return Err(anyhow!(REMOVED_ENGINE_MSG)),
        AgentKind::ClaudeBridge => {
            let cmd_ref = session.command.as_deref().filter(|s| !s.trim().is_empty());
            let is_native = match cmd_ref {
                None => true,
                Some(c) if claude_cli::is_native_claude_command(Some(c)) => true,
                Some(c) => state
                    .db
                    .get_bridge(c.to_string())
                    .await?
                    .map(|b| matches!(b.kind, BridgeKind::NativeGlibcClaude))
                    .unwrap_or(false),
            };
            if is_native {
                let resume_sid = state
                    .db
                    .get_setting(format!("claude_sid:{}", session.id))
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| {
                        let t = s.trim();
                        !t.is_empty() && t != "default"
                    });
                let sub = match cmd_ref {
                    Some(c) if c.starts_with("native_glibc:") => c
                        .strip_prefix("native_glibc:")
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("claude"),
                    _ => "claude",
                };
                build_native_glibc_claude_launch(&state.prefix_dir, sub, resume_sid.as_deref())
            } else {
                let id = ensure_session_pty(state, &session, &worktree).await?;
                return Ok((id, false));
            }
        }
        AgentKind::PtyTerminal => {
            let id = ensure_session_pty(state, &session, &worktree).await?;
            return Ok((id, false));
        }
        AgentKind::DirectLlm | AgentKind::GenericAcp => (default_shell(&state.prefix_dir), vec![]),
    };

    let pty_id = format!("pty-{}", &Uuid::new_v4().to_string()[..8]);
    let secret_keys = if is_agent_tui {
        engine_secret_keys(&session.agent_kind)
    } else {
        // NVIDIA backup keys never enter a terminal environment.
        TERMINAL_SECRET_KEYS
    };
    let mut env = state
        .child_env(
            Some(&session.id),
            secret_keys,
            if is_agent_tui { Some(&session.agent_kind) } else { None },
        )
        .await;
    let is_claude = session.agent_kind == AgentKind::ClaudeBridge;
    if is_claude {
        env.extend(claude_terminal_env(state, &session.id).await);
    }
    let wt_path = Path::new(&worktree.path);
    let bin = if raw_bin == "sh" {
        default_shell(&state.prefix_dir)
    } else {
        resolve_executable(&raw_bin, Some(&state.prefix_dir), &env)
            .to_string_lossy()
            .to_string()
    };

    state
        .pty
        .spawn(pty_id.clone(), &bin, &args, wt_path, &env, 32, 100)?;
    if is_agent_tui {
        state.runs.register_tui(&session.id, &pty_id);
    }
    if is_claude {
        claude_terminal::follow(state.clone(), session.id.clone(), pty_id.clone());
    }
    state
        .db
        .update_session_pty(session.id.clone(), Some(pty_id.clone()))
        .await?;
    if let Some(updated) = state.db.get_session(session.id.clone()).await? {
        state.emit(WsBroadcast::SessionUpdated { session: updated });
    }
    Ok((pty_id, false))
}

pub async fn build_agent_request(
    state: &AppState,
    session: &Session,
    worktree: &Worktree,
    project: &saisoe_core::Project,
    prompt: String,
    history: Vec<HistoryTurn>,
) -> AgentTurnRequest {
    let board_preamble = build_board_preamble(Path::new(&project.root_path));
    let secrets = state.secrets_for_turn(&session.agent_kind).await;
    let extra_env = state
        .child_env(
            Some(&session.id),
            engine_secret_keys(&session.agent_kind),
            Some(&session.agent_kind),
        )
        .await;
    let sid_key = session
        .agent_kind
        .session_id_setting_prefix()
        .map(|p| format!("{p}:{}", session.id));
    let resume_session_id = match sid_key {
        Some(key) => state
            .db
            .get_setting(key)
            .await
            .ok()
            .flatten()
            .filter(|s| {
                let t = s.trim();
                !t.is_empty() && t != "default"
            }),
        None => None,
    };
    // Offline-only: a model the session picked earlier (cloud combo,
    // another OpenCode provider, ...) must not bypass the local GGUF
    // route. The persisted session model is left untouched so it
    // comes back when offline mode is switched off.
    let secrets_snapshot = state.secrets_snapshot().await;
    let mode = crate::offline::routing_mode(&secrets_snapshot);
    let offline_model = secrets_snapshot
        .get(crate::offline::KEY_OFFLINE_MODEL)
        .cloned()
        .unwrap_or_default();
    let model = crate::state::offline_turn_model(&session.agent_kind, &mode, &offline_model)
        .unwrap_or_else(|| session.model.clone());
    AgentTurnRequest {
        session_id: session.id.clone(),
        project_id: session.project_id.clone(),
        worktree_path: PathBuf::from(&worktree.path),
        project_root: PathBuf::from(&project.root_path),
        prompt,
        provider: session.provider.clone(),
        model,
        command: session.command.clone(),
        system_preamble: board_preamble,
        secrets,
        prefix_dir: Some(state.prefix_dir.clone()),
        extra_env,
        daemon_url: state.daemon_url.clone(),
        daemon_token: state.auth.agent_token(&session.id),
        saisoe_ctl_path: state.saisoe_ctl_path.clone(),
        auto_approve: session.auto_approve,
        resume_session_id,
        history,
        max_turns: 12,
    }
}

/// AGY's ACP server only advertises its built-in Gemini labels; with the
/// 9router preset driving AGY, every label is rewritten to the
/// AGY-effective model by the daemon proxy, so the picker shows that
/// model instead of a Gemini label that will never actually run.
/// Built-in source: leave AGY's own advertised model list untouched,
/// so the picker shows the real AGY models. The relabel is cosmetic
/// either way — routing is decided by env/settings/proxy rewrite,
/// never by what the picker displays (see nine_router::agy_picker_label).
async fn relabel_agy_model_option(state: &AppState, session: &Session, info: &mut AcpSessionInfo) {
    if session.agent_kind != AgentKind::AgyCli {
        return;
    }
    let Ok(Some(preset)) = state.effective_nine_router_preset().await else {
        return;
    };
    let offline_mode = crate::offline::routing_mode(&state.secrets_snapshot().await) == "offline";
    let Some(label) = crate::nine_router::agy_picker_label(&preset, offline_mode) else {
        return;
    };
    for opt in info.config_options.iter_mut() {
        if opt.id == "model" || opt.category == "model" {
            let current = opt.current_value.clone();
            opt.options = vec![saisoe_agents::acp::AcpOptionChoice {
                value: current,
                name: label.clone(),
                description: "Preset model via daemon proxy; AGY label rewritten".into(),
                group: String::new(),
            }];
        }
    }
}

pub async fn probe_acp_options(state: &AppState, session_id: &str) -> Result<AcpSessionInfo> {
    let session = state
        .db
        .get_session(session_id.to_string())
        .await?
        .ok_or_else(|| anyhow!("session {session_id} not found"))?;
    if !session.agent_kind.is_acp() {
        return Err(anyhow!("session is not an ACP agent"));
    }
    if session.agent_kind.is_removed() {
        return Err(anyhow!(REMOVED_ENGINE_MSG));
    }
    let worktree = state
        .db
        .get_worktree(session.worktree_id.clone())
        .await?
        .ok_or_else(|| anyhow!("worktree not found"))?;
    let project = state
        .db
        .get_project(session.project_id.clone())
        .await?
        .ok_or_else(|| anyhow!("project not found"))?;
    let req = build_agent_request(state, &session, &worktree, &project, String::new(), vec![]).await;
    let executor: Arc<dyn ToolExecutor> = Arc::new(DaemonToolExecutor {
        state: state.clone(),
    });
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let mut info = state.acp.ensure_connected(&req, executor, cancel_rx).await?;
    relabel_agy_model_option(state, &session, &mut info).await;

    let acp_sid = info.acp_session_id.trim();
    if !acp_sid.is_empty() && acp_sid != "default" {
        if let Some(prefix) = session.agent_kind.session_id_setting_prefix() {
            let _ = state
                .db
                .set_setting(format!("{prefix}:{session_id}"), acp_sid.to_string())
                .await;
        }
    }

    if let Some(model_opt) = info
        .config_options
        .iter()
        .find(|o| o.id == "model" || o.category == "model")
    {
        let current = model_opt.current_value.trim();
        // Built-in AGY wins over offline routing, so its reported
        // built-in label is real and may persist as session model.
        let secrets_now = state.secrets_snapshot().await;
        let offline_mode = crate::offline::routing_mode(&secrets_now) == "offline"
            && !(session.agent_kind == AgentKind::AgyCli
                && crate::nine_router::agy_builtin_from_secrets(&secrets_now));
        if !offline_mode && !current.is_empty() && session.model != current {
            let _ = state
                .db
                .update_session_model(session.id.clone(), None, current.to_string())
                .await;
            if let Ok(Some(updated)) = state.db.get_session(session.id).await {
                state.emit(WsBroadcast::SessionUpdated { session: updated });
            }
        }
    }

    Ok(info)
}

pub async fn set_acp_option(
    state: &AppState,
    session_id: &str,
    config_id: &str,
    value: &str,
) -> Result<AcpSessionInfo> {
    // Offline-only: OpenCode's provider/model prefix chooses the
    // endpoint, so picking another provider would bypass the local
    // GGUF route. AGY labels are rewritten by the proxy and stay
    // allowed. Turn-time override (build_agent_request) is the second
    // line of defence.
    if config_id == "model" {
        let secrets = state.secrets_snapshot().await;
        if crate::offline::routing_mode(&secrets) == "offline" {
            if let Ok(Some(session)) = state.db.get_session(session_id.to_string()).await {
                if session.agent_kind == AgentKind::OpenCodeAcp {
                    let offline_model = secrets
                        .get(crate::offline::KEY_OFFLINE_MODEL)
                        .cloned()
                        .unwrap_or_default();
                    let expected = format!("nine-router/{offline_model}");
                    if value.trim() != expected {
                        return Err(anyhow!(
                            "Offline mode is on: OpenCode is locked to the local model ({expected}). Switch routing mode in Settings -> Models to pick another model."
                        ));
                    }
                }
            }
        }
    }
    let mut info = match state.acp.set_option(session_id, config_id, value).await {
        Ok(i) => i,
        Err(_) => {
            let _ = probe_acp_options(state, session_id).await?;
            state.acp.set_option(session_id, config_id, value).await?
        }
    };

    if let Ok(Some(session)) = state.db.get_session(session_id.to_string()).await {
        relabel_agy_model_option(state, &session, &mut info).await;
    }
    let is_model = config_id == "model"
        || info
            .config_options
            .iter()
            .any(|o| o.id == config_id && o.category == "model");
    if is_model {
        let _ = state
            .db
            .update_session_model(session_id.to_string(), None, value.to_string())
            .await;
        if let Ok(Some(updated)) = state.db.get_session(session_id.to_string()).await {
            state.emit(WsBroadcast::SessionUpdated { session: updated });
        }
    }
    Ok(info)
}

pub fn default_shell(prefix_dir: &Path) -> String {
    for cand in [
        prefix_dir.join("bin/saisoe/bash"),
        prefix_dir.join("bin/bash"),
        prefix_dir.join("bin/sh"),
    ] {
        if cand.exists() {
            return cand.to_string_lossy().to_string();
        }
    }
    if let Ok(sh) = std::env::var("SHELL") {
        if !sh.trim().is_empty() && Path::new(&sh).exists() {
            return sh;
        }
    }
    for cand in ["/bin/bash", "/bin/sh", "/system/bin/sh"] {
        if Path::new(cand).exists() {
            return cand.to_string();
        }
    }
    "sh".to_string()
}

pub async fn spawn_worker(
    state: &AppState,
    parent_session_id: &str,
    req: SpawnWorkerRequest,
) -> Result<Session> {
    let parent = state
        .db
        .get_session(parent_session_id.to_string())
        .await?
        .ok_or_else(|| anyhow!("parent session {parent_session_id} not found"))?;
    let project = state
        .db
        .get_project(parent.project_id.clone())
        .await?
        .ok_or_else(|| anyhow!("project {} not found", parent.project_id))?;

    let all_sessions = state.db.list_sessions(Some(project.id.clone())).await?;
    let working_count = all_sessions
        .iter()
        .filter(|s| s.status == SessionStatus::Working && s.parent_session_id.is_some())
        .count();
    let max_workers = *state.max_workers.read().await;
    if working_count >= max_workers {
        return Err(anyhow!(
            "worker concurrency cap reached ({working_count}/{max_workers} active workers). Wait for a worker or raise the cap in Settings."
        ));
    }

    let worktree = if req.create_worktree && project.is_git {
        let slug = slugify(&req.title);
        let suffix = &Uuid::new_v4().to_string()[..6];
        let wt_name = format!("{slug}-{suffix}");
        let branch = req
            .branch
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| format!("saisoe/{wt_name}"));
        let wt_path = state
            .data_dir
            .join("worktrees")
            .join(&project.id)
            .join(&wt_name);
        git::create_worktree(Path::new(&project.root_path), &wt_path, &branch, None)?;
        let wt = Worktree {
            id: Uuid::new_v4().to_string(),
            project_id: project.id.clone(),
            name: wt_name,
            path: wt_path.to_string_lossy().to_string(),
            branch,
            is_main: false,
            created_at: Utc::now(),
        };
        state.db.insert_worktree(wt).await?
    } else {
        state
            .db
            .get_worktree(parent.worktree_id.clone())
            .await?
            .ok_or_else(|| anyhow!("parent worktree not found"))?
    };

    let kind = req
        .agent_kind
        .as_deref()
        .map(AgentKind::parse)
        .unwrap_or_else(|| parent.agent_kind.clone());
    if kind.is_removed() {
        return Err(anyhow!(REMOVED_ENGINE_MSG));
    }
    let provider = req
        .provider
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| parent.provider.clone());
    let model = req
        .model
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| parent.model.clone());
    let now = Utc::now();

    let worker = Session {
        id: Uuid::new_v4().to_string(),
        project_id: project.id.clone(),
        worktree_id: worktree.id.clone(),
        parent_session_id: Some(parent.id.clone()),
        handoff_from_session_id: None,
        title: req.title.clone(),
        agent_kind: kind.clone(),
        provider,
        model,
        command: req
            .command
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                if kind == parent.agent_kind {
                    parent.command.clone()
                } else {
                    kind.default_command().map(String::from)
                }
            }),
        status: SessionStatus::Idle,
        unread: false,
        auto_approve: req.auto_approve.unwrap_or(parent.auto_approve),
        pty_id: None,
        created_at: now,
        updated_at: now,
    };

    let worker = state.db.insert_session(worker).await?;
    state.emit(WsBroadcast::SessionUpdated {
        session: worker.clone(),
    });

    if req.log_to_board.unwrap_or(true) {
        let _ = board::append_board_entry(
            Path::new(&project.root_path),
            "BOARD.md",
            &format!("Worker spawned: {}", worker.title),
            &format!(
                "- Session: `{}`\n- Parent: `{}`\n- Worktree: `{}` (`{}`)\n- Task: {}",
                worker.id, parent.id, worktree.name, worktree.branch, req.task_prompt
            ),
        );
        state.emit(WsBroadcast::BoardUpdated {
            project_id: project.id.clone(),
            doc: "BOARD.md".into(),
        });
    }

    append_and_emit(
        state,
        &parent.id,
        CanonicalEventKind::SystemNotice {
            level: "info".into(),
            text: format!(
                "Spawned worker `{}` ({}) on branch `{}`.",
                worker.title, worker.id, worktree.branch
            ),
        },
    )
    .await?;

    if !req.task_prompt.trim().is_empty() {
        start_turn(state.clone(), worker.id.clone(), req.task_prompt, true).await?;
    }

    Ok(state
        .db
        .get_session(worker.id.clone())
        .await?
        .unwrap_or(worker))
}

struct SessionContext {
    request: Option<String>,
    digest: String,
    touched_files: Vec<String>,
}

async fn collect_context(
    state: &AppState,
    source: &Session,
    worktree: &Worktree,
) -> Result<SessionContext> {
    sync_claude_terminal(state, &source.id).await;
    let messages = state.db.list_user_messages(source.id.clone()).await?;
    let recent_events = state.db.list_events(source.id.clone(), 400).await?;
    let request = original_request(&messages);
    let digest = digest_session(request.as_deref(), &messages, &recent_events);

    let mut candidates: Vec<String> = git::status_files(Path::new(&worktree.path))
        .unwrap_or_default()
        .into_iter()
        .map(|file| file.path)
        .collect();
    candidates.extend(written_files(&recent_events, &worktree.path));
    if !git::is_git_repo(Path::new(&worktree.path)) {
        let root = PathBuf::from(&worktree.path);
        let since = source.created_at.into();
        candidates.extend(
            tokio::task::spawn_blocking(move || files_modified_since(&root, since, 40)).await?,
        );
    }
    let mut touched_files = Vec::new();
    for path in candidates {
        if !touched_files.contains(&path) {
            touched_files.push(path);
        }
    }
    Ok(SessionContext {
        request,
        digest,
        touched_files,
    })
}

/// Sends a message together with the context of another session in the same project.
/// The chat shows only the message and a note about where the context came from.
pub async fn start_turn_with_context(
    state: AppState,
    session_id: String,
    prompt: String,
    source_id: String,
) -> Result<()> {
    let session = state
        .db
        .get_session(session_id.clone())
        .await?
        .ok_or_else(|| anyhow!("session {session_id} not found"))?;
    let source = state
        .db
        .get_session(source_id.clone())
        .await?
        .filter(|source| source.id != session.id && source.project_id == session.project_id)
        .ok_or_else(|| anyhow!("context session {source_id} not found in this project"))?;
    let worktree = state
        .db
        .get_worktree(source.worktree_id.clone())
        .await?
        .ok_or_else(|| anyhow!("worktree not found"))?;
    if session.agent_kind == AgentKind::PtyTerminal
        || (session.agent_kind == AgentKind::ClaudeBridge
            && !is_native_claude_session(&state, &session).await)
    {
        return Err(anyhow!("this session runs in a terminal and cannot receive context"));
    }
    let context = collect_context(&state, &source, &worktree).await?;
    let packet = context_packet(&source, &context.digest, &context.touched_files);

    append_and_emit(
        &state,
        &session_id,
        CanonicalEventKind::SystemNotice {
            level: "info".into(),
            text: format!("Added context from “{}”.", source.title),
        },
    )
    .await?;
    append_and_emit(
        &state,
        &session_id,
        CanonicalEventKind::UserMessage {
            text: prompt.clone(),
        },
    )
    .await?;
    start_turn(state, session_id, format!("{packet}{prompt}"), false).await
}

pub async fn handoff_session(
    state: &AppState,
    source_session_id: &str,
    req: HandoffRequest,
) -> Result<(HandoffPacket, Session)> {
    let source = state
        .db
        .get_session(source_session_id.to_string())
        .await?
        .ok_or_else(|| anyhow!("source session {source_session_id} not found"))?;
    let project = state
        .db
        .get_project(source.project_id.clone())
        .await?
        .ok_or_else(|| anyhow!("project not found"))?;
    let source_wt = state
        .db
        .get_worktree(source.worktree_id.clone())
        .await?
        .ok_or_else(|| anyhow!("worktree not found"))?;

    let SessionContext {
        request,
        digest,
        touched_files,
    } = collect_context(state, &source, &source_wt).await?;
    let instructions = req.next_instructions.trim();
    let candidates = [request.as_deref().unwrap_or(""), instructions];
    let goal = Some(req.goal.trim())
        .filter(|goal| !goal.is_empty())
        .or_else(|| candidates.into_iter().find(|text| !is_brief(text)))
        .or_else(|| candidates.into_iter().find(|text| !text.is_empty()))
        .unwrap_or("Continue the task")
        .to_string();

    let mut summary = req.summary.trim().to_string();
    if summary == req.goal.trim() || summary == instructions {
        summary.clear();
    }
    if !digest.is_empty() {
        if !summary.is_empty() {
            summary.push_str("\n\n");
        }
        summary.push_str("### From the session history\n");
        summary.push_str(&digest);
    }

    let target_wt = if req.create_worktree && project.is_git {
        let slug = slugify(&goal);
        let suffix = &Uuid::new_v4().to_string()[..6];
        let wt_name = format!("handoff-{slug}-{suffix}");
        let branch = format!("saisoe/{wt_name}");
        let wt_path = state
            .data_dir
            .join("worktrees")
            .join(&project.id)
            .join(&wt_name);
        git::create_worktree(Path::new(&project.root_path), &wt_path, &branch, None)?;
        let wt = Worktree {
            id: Uuid::new_v4().to_string(),
            project_id: project.id.clone(),
            name: wt_name,
            path: wt_path.to_string_lossy().to_string(),
            branch,
            is_main: false,
            created_at: Utc::now(),
        };
        state.db.insert_worktree(wt).await?
    } else {
        source_wt.clone()
    };

    let git_diff_excerpt = if req.include_diff {
        let mut diff = git::unified_diff(Path::new(&source_wt.path), None).unwrap_or_default();
        truncate_text(&mut diff, 4000);
        diff
    } else {
        String::new()
    };

    let target_kind = AgentKind::parse(&req.target_agent_kind);
    if target_kind.is_removed() {
        return Err(anyhow!(REMOVED_ENGINE_MSG));
    }
    let target_provider = req
        .target_provider
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_provider_for(&target_kind).to_string());
    let target_model = req
        .target_model
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if target_kind == source.agent_kind && target_provider == source.provider {
                source.model.clone()
            } else {
                String::new()
            }
        });
    let target_title = req
        .title
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{} → {}", source.title, target_kind.display_name()));

    let now = Utc::now();
    let target = Session {
        id: Uuid::new_v4().to_string(),
        project_id: project.id.clone(),
        worktree_id: target_wt.id.clone(),
        parent_session_id: source.parent_session_id.clone(),
        handoff_from_session_id: Some(source.id.clone()),
        title: target_title,
        agent_kind: target_kind.clone(),
        provider: target_provider,
        model: target_model,
        command: req
            .target_command
            .filter(|s| !s.trim().is_empty())
            .or_else(|| target_kind.default_command().map(String::from)),
        status: SessionStatus::Idle,
        unread: true,
        auto_approve: req.auto_approve.unwrap_or(source.auto_approve),
        pty_id: None,
        created_at: now,
        updated_at: now,
    };
    let target = state.db.insert_session(target).await?;

    let packet = HandoffPacket {
        id: Uuid::new_v4().to_string(),
        source_session_id: source.id.clone(),
        target_session_id: target.id.clone(),
        source_agent: source.agent_kind.as_str().to_string(),
        target_agent: target.agent_kind.as_str().to_string(),
        goal,
        summary,
        decisions: req.decisions.clone(),
        touched_files,
        git_diff_excerpt,
        next_instructions: if instructions.is_empty() {
            "Continue from where the previous session stopped.".into()
        } else {
            instructions.to_string()
        },
        created_at: now,
    };
    let packet = state.db.insert_handoff(packet).await?;
    state.emit(WsBroadcast::HandoffCreated {
        handoff: packet.clone(),
    });
    state.emit(WsBroadcast::SessionUpdated {
        session: target.clone(),
    });

    append_and_emit(
        state,
        &source.id,
        CanonicalEventKind::HandoffNotice {
            handoff_id: packet.id.clone(),
            direction: "outgoing".into(),
            peer_session_id: target.id.clone(),
            peer_agent: target.agent_kind.display_name().to_string(),
            summary: packet.goal.clone(),
        },
    )
    .await?;
    append_and_emit(
        state,
        &target.id,
        CanonicalEventKind::HandoffNotice {
            handoff_id: packet.id.clone(),
            direction: "incoming".into(),
            peer_session_id: source.id.clone(),
            peer_agent: source.agent_kind.display_name().to_string(),
            summary: packet.goal.clone(),
        },
    )
    .await?;

    let board_excerpts = read_board_excerpts(Path::new(&project.root_path));
    let packet_md = build_handoff_context_packet(&packet, &board_excerpts);

    if matches!(target.agent_kind, AgentKind::ClaudeBridge | AgentKind::PtyTerminal) {
        let md_path = write_bridge_handoff_file(Path::new(&project.root_path), &packet_md)
            .unwrap_or_else(|_| ".saisoe/context/HANDOFF.md".into());
        let is_native_glibc = is_native_claude_session(state, &target).await;
        if is_native_glibc {
            append_and_emit(
                state,
                &target.id,
                CanonicalEventKind::SystemNotice {
                    level: "info".into(),
                    text: format!(
                        "Handoff Context Packet written to `{md_path}`. Starting Native Claude Code turn…"
                    ),
                },
            )
            .await?;
            start_turn(state.clone(), target.id.clone(), packet_md, true).await?;
        } else {
            append_and_emit(
                state,
                &target.id,
                CanonicalEventKind::SystemNotice {
                    level: "info".into(),
                    text: format!(
                        "Handoff Context Packet written to `{md_path}`. Open the terminal and instruct the agent to read it."
                    ),
                },
            )
            .await?;
        }
    } else {
        start_turn(state.clone(), target.id.clone(), packet_md, true).await?;
    }

    let fresh_target = state
        .db
        .get_session(target.id.clone())
        .await?
        .unwrap_or(target);
    Ok((packet, fresh_target))
}

pub async fn send_inter_agent_message(
    state: &AppState,
    from_session_id: Option<String>,
    to_session_id: &str,
    content: &str,
    trigger_turn: bool,
) -> Result<InterAgentMessage> {
    let from_id = from_session_id.unwrap_or_else(|| "user".into());
    let msg = InterAgentMessage {
        id: Uuid::new_v4().to_string(),
        from_session_id: from_id.clone(),
        to_session_id: to_session_id.to_string(),
        content: content.to_string(),
        created_at: Utc::now(),
    };
    let msg = state.db.insert_agent_message(msg).await?;

    let payload = CanonicalEventKind::AgentMessage {
        from_session_id: from_id.clone(),
        to_session_id: to_session_id.to_string(),
        text: content.to_string(),
    };
    append_and_emit(state, to_session_id, payload.clone()).await?;
    if from_id != "user" && from_id != to_session_id {
        let _ = append_and_emit(state, &from_id, payload).await;
    }

    if trigger_turn {
        let prompt = format!("[Inter-agent message from session `{from_id}`]:\n{content}");
        start_turn(state.clone(), to_session_id.to_string(), prompt, false).await?;
    }

    Ok(msg)
}

pub async fn wait_for_sessions(
    state: &AppState,
    session_ids: &[String],
    timeout_secs: u64,
) -> Result<Vec<Session>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 600));
    let mut rx = state.event_tx.subscribe();
    let check_all = || async {
        let mut results = Vec::new();
        let mut all_done = true;
        for sid in session_ids {
            if let Some(s) = state.db.get_session(sid.clone()).await? {
                if !s.status.is_terminal_state() {
                    all_done = false;
                }
                results.push(s);
            }
        }
        Ok::<(Vec<Session>, bool), anyhow::Error>((results, all_done))
    };

    loop {
        let (results, all_done) = check_all().await?;
        if all_done || tokio::time::Instant::now() >= deadline {
            return Ok(results);
        }

        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(WsBroadcast::SessionUpdated { session }) => {
                        if !session_ids.iter().any(|id| id == &session.id) {
                            continue;
                        }
                    }
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        let (res, _) = check_all().await?;
                        return Ok(res);
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                let (res, _) = check_all().await?;
                return Ok(res);
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

pub async fn resolve_pending_approval(
    state: &AppState,
    approval_id: &str,
    approved: bool,
    reason: Option<String>,
) -> Result<ApprovalItem> {
    let item = state
        .db
        .resolve_approval(approval_id.to_string(), approved)
        .await?
        .ok_or_else(|| anyhow!("approval {approval_id} not found"))?;
    state.emit(WsBroadcast::ApprovalResolved {
        approval: item.clone(),
    });
    append_and_emit(
        state,
        &item.session_id,
        CanonicalEventKind::ApprovalDecision {
            approval_id: item.id.clone(),
            approved,
            reason,
        },
    )
    .await?;
    if let Some(tx) = state
        .pending_approvals
        .lock()
        .unwrap()
        .remove(approval_id)
    {
        let _ = tx.send(approved);
    }
    Ok(item)
}

pub struct DaemonToolExecutor {
    pub state: AppState,
}

#[async_trait]
impl ToolExecutor for DaemonToolExecutor {
    async fn execute_tool(
        &self,
        session_id: &str,
        tool_name: &str,
        args: Value,
        cancel: watch::Receiver<bool>,
    ) -> ToolExecutionResult {
        let res = self.execute_inner(session_id, tool_name, args, cancel).await;
        match res {
            Ok(out) => ToolExecutionResult {
                output: out,
                is_error: false,
            },
            Err(e) => ToolExecutionResult {
                output: format!("error: {e:#}"),
                is_error: true,
            },
        }
    }

    async fn request_permission(
        &self,
        session_id: &str,
        tool_name: &str,
        summary: &str,
        args: Value,
        mut cancel: watch::Receiver<bool>,
    ) -> bool {
        let Ok(Some(session)) = self.state.db.get_session(session_id.to_string()).await else {
            return false;
        };
        if session.auto_approve {
            return true;
        }
        let approval_id = Uuid::new_v4().to_string();
        let item = ApprovalItem {
            id: approval_id.clone(),
            session_id: session_id.to_string(),
            tool_name: tool_name.to_string(),
            summary: summary.to_string(),
            args: args.clone(),
            status: "pending".into(),
            created_at: Utc::now(),
            resolved_at: None,
        };
        if self.state.db.insert_approval(item.clone()).await.is_err() {
            return false;
        }
        let (tx, rx) = oneshot::channel::<bool>();
        self.state
            .pending_approvals
            .lock()
            .unwrap()
            .insert(approval_id.clone(), tx);
        self.state.emit(WsBroadcast::ApprovalCreated { approval: item });
        let _ = append_and_emit(
            &self.state,
            session_id,
            CanonicalEventKind::ApprovalRequest {
                approval_id: approval_id.clone(),
                tool_name: tool_name.to_string(),
                summary: summary.to_string(),
                args,
            },
        )
        .await;
        let _ = set_session_status(&self.state, session_id, SessionStatus::Blocked, Some(true)).await;

        let approved = tokio::select! {
            res = rx => res.unwrap_or(false),
            _ = cancel.changed() => false,
        };
        let _ = set_session_status(&self.state, session_id, SessionStatus::Working, Some(false)).await;
        approved
    }
}

impl DaemonToolExecutor {
    async fn execute_inner(
        &self,
        session_id: &str,
        tool_name: &str,
        args: Value,
        cancel: watch::Receiver<bool>,
    ) -> Result<String> {
        let session = self
            .state
            .db
            .get_session(session_id.to_string())
            .await?
            .ok_or_else(|| anyhow!("session not found"))?;
        let worktree = self
            .state
            .db
            .get_worktree(session.worktree_id.clone())
            .await?
            .ok_or_else(|| anyhow!("worktree not found"))?;
        let project = self
            .state
            .db
            .get_project(session.project_id.clone())
            .await?
            .ok_or_else(|| anyhow!("project not found"))?;
        let wt_root = PathBuf::from(&worktree.path);
        let proj_root = PathBuf::from(&project.root_path);

        match tool_name {
            "read_file" => {
                let rel = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing path"))?;
                let target = git::safe_join(&wt_root, rel)?;
                let mut content = std::fs::read_to_string(&target)?;
                truncate_text(&mut content, 24_000);
                Ok(content)
            }
            "write_file" => {
                let rel = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing path"))?;
                let content = args
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let allowed = self
                    .request_permission(
                        session_id,
                        "write_file",
                        &format!("Write {} ({} bytes)", rel, content.len()),
                        args.clone(),
                        cancel,
                    )
                    .await;
                if !allowed {
                    return Err(anyhow!("user rejected write_file on {rel}"));
                }
                let target = git::safe_join(&wt_root, rel)?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, content)?;
                Ok(format!("Wrote {} bytes to {rel}", content.len()))
            }
            "edit_file" => {
                let rel = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing path"))?;
                let old_text = args
                    .get("old_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing old_text"))?;
                let new_text = args
                    .get("new_text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let allowed = self
                    .request_permission(
                        session_id,
                        "edit_file",
                        &format!("Edit {rel}"),
                        args.clone(),
                        cancel,
                    )
                    .await;
                if !allowed {
                    return Err(anyhow!("user rejected edit_file on {rel}"));
                }
                let target = git::safe_join(&wt_root, rel)?;
                let body = std::fs::read_to_string(&target)?;
                let count = body.matches(old_text).count();
                if count == 0 {
                    return Err(anyhow!("old_text not found in {rel}"));
                }
                if count > 1 {
                    return Err(anyhow!("old_text matched {count} times in {rel}; be more specific"));
                }
                std::fs::write(&target, body.replacen(old_text, new_text, 1))?;
                Ok(format!("Edited {rel}"))
            }
            "list_files" => {
                let depth = args.get("max_depth").and_then(Value::as_u64).unwrap_or(4) as usize;
                let entries = git::list_files_tree(&wt_root, depth.clamp(1, 8))?;
                Ok(serde_json::to_string_pretty(&entries)?)
            }
            "search_text" => {
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing query"))?;
                let re = Regex::new(query)
                    .or_else(|_| Regex::new(&regex::escape(query)))?;
                let mut hits = Vec::new();
                for entry in WalkDir::new(&wt_root)
                    .into_iter()
                    .filter_entry(|e| {
                        let name = e.file_name().to_string_lossy();
                        !(e.file_type().is_dir()
                            && matches!(name.as_ref(), ".git" | "node_modules" | "target"))
                    })
                    .flatten()
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    if let Ok(text) = std::fs::read_to_string(entry.path()) {
                        let rel = entry
                            .path()
                            .strip_prefix(&wt_root)
                            .unwrap_or(entry.path())
                            .to_string_lossy();
                        for (idx, line) in text.lines().enumerate() {
                            if re.is_match(line) {
                                hits.push(format!("{rel}:{}: {}", idx + 1, line.trim()));
                                if hits.len() >= 100 {
                                    break;
                                }
                            }
                        }
                    }
                    if hits.len() >= 100 {
                        break;
                    }
                }
                Ok(if hits.is_empty() {
                    "No matches found.".into()
                } else {
                    hits.join("\n")
                })
            }
            "run_shell" => {
                let command = args
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing command"))?;
                let allowed = self
                    .request_permission(
                        session_id,
                        "run_shell",
                        command,
                        args.clone(),
                        cancel,
                    )
                    .await;
                if !allowed {
                    return Err(anyhow!("user rejected command: {command}"));
                }
                let env = self.state.child_env(Some(session_id), &[], None).await;
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-c")
                    .arg(command)
                    .current_dir(&wt_root)
                    .envs(env);
                let output = tokio::time::timeout(Duration::from_secs(60), cmd.output())
                    .await
                    .map_err(|_| anyhow!("command timed out after 60s"))??;
                let mut text = format!(
                    "exit={}\nstdout:\n{}\nstderr:\n{}",
                    output.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                truncate_text(&mut text, 16_000);
                Ok(text)
            }
            "saisoe_session_list" => {
                let list = self.state.db.list_sessions(Some(project.id)).await?;
                Ok(serde_json::to_string_pretty(&list)?)
            }
            "saisoe_session_read" => {
                let sid = args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing session_id"))?;
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                let messages_only = args.get("messages_only").and_then(Value::as_bool);
                let max_chars = args.get("max_tool_chars").and_then(Value::as_u64);
                let events = read_session_for_agent(
                    &self.state,
                    sid,
                    limit,
                    messages_only.unwrap_or(false),
                    max_chars.unwrap_or(2000) as usize,
                )
                .await?;
                Ok(serde_json::to_string_pretty(&events)?)
            }
            "saisoe_spawn_worker" => {
                let mut req: SpawnWorkerRequest = serde_json::from_value(args)?;
                req.auto_approve =
                    clamp_auto_approve(&self.state, session_id, req.auto_approve).await;
                let worker = spawn_worker(&self.state, session_id, req).await?;
                Ok(serde_json::to_string_pretty(&worker)?)
            }
            "saisoe_handoff" => {
                let mut req: HandoffRequest = serde_json::from_value(args)?;
                req.auto_approve =
                    clamp_auto_approve(&self.state, session_id, req.auto_approve).await;
                let (pkt, target) = handoff_session(&self.state, session_id, req).await?;
                Ok(serde_json::to_string_pretty(&json!({
                    "handoff": pkt,
                    "target_session": target
                }))?)
            }
            "saisoe_send_message" => {
                let to = args
                    .get("to_session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing to_session_id"))?;
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                let trigger = args.get("trigger_turn").and_then(Value::as_bool).unwrap_or(true);
                let msg = send_inter_agent_message(
                    &self.state,
                    Some(session_id.to_string()),
                    to,
                    content,
                    trigger,
                )
                .await?;
                Ok(serde_json::to_string_pretty(&msg)?)
            }
            "saisoe_wait" => {
                let ids: Vec<String> = args
                    .get("session_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                let timeout = args.get("timeout_secs").and_then(Value::as_u64).unwrap_or(60);
                let results = wait_for_sessions(&self.state, &ids, timeout).await?;
                Ok(serde_json::to_string_pretty(&results)?)
            }
            "saisoe_board_read" => {
                let doc = args.get("doc").and_then(Value::as_str).unwrap_or("BOARD.md");
                let res = board::read_board_doc(&proj_root, doc)?;
                Ok(res.content)
            }
            "saisoe_board_write" => {
                let doc = args.get("doc").and_then(Value::as_str).unwrap_or("BOARD.md");
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                let append = args.get("append").and_then(Value::as_bool).unwrap_or(true);
                let saved = if append {
                    board::append_board_entry(&proj_root, doc, &session.title, content)?
                } else {
                    board::write_board_doc(&proj_root, doc, content)?
                };
                self.state.emit(WsBroadcast::BoardUpdated {
                    project_id: project.id,
                    doc: doc.to_string(),
                });
                Ok(format!("Updated {doc} ({} bytes)", saved.content.len()))
            }
            "saisoe_git_diff" => {
                let fp = args.get("file_path").and_then(Value::as_str);
                let diff = git::unified_diff(&wt_root, fp)?;
                Ok(diff)
            }
            other => Err(anyhow!("unknown tool: {other}")),
        }
    }
}

fn read_board_excerpts(project_root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for name in ["PLAN.md", "DECISIONS.md", "BOARD.md"] {
        if let Ok(doc) = board::read_board_doc(project_root, name) {
            // An untouched template says nothing about the project.
            if board::is_default_doc(name, &doc.content) {
                continue;
            }
            let mut content = doc.content;
            truncate_text(&mut content, 2000);
            out.push((name.to_string(), content));
        }
    }
    out
}

fn build_board_preamble(project_root: &Path) -> String {
    let docs = read_board_excerpts(project_root);
    // Always carry the browser-first rule: this preamble reaches Claude
    // (--append-system-prompt, every turn) and Codex/ACP engines
    // (OpenCode, AGY) on their first prompt. Without it engines reached
    // for external Chrome unless the user explicitly said otherwise.
    let mut out = String::from(saisoe_agents::BROWSER_FIRST_INSTRUCTION);
    out.push('\n');
    for (name, body) in docs {
        if !body.trim().is_empty() {
            out.push_str(&format!("\n## Shared Context: {name}\n{}\n", body.trim()));
        }
    }
    out
}

fn slugify(s: &str) -> String {
    let out: String = s
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = out.trim_matches('-').to_string();
    let short = if trimmed.len() > 24 {
        trimmed[..24].trim_end_matches('-').to_string()
    } else {
        trimmed
    };
    if short.is_empty() {
        "task".into()
    } else {
        short
    }
}

fn default_provider_for(kind: &AgentKind) -> &'static str {
    kind.default_provider()
}
