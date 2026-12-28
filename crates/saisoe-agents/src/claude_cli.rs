use crate::{AgentStreamEvent, AgentTurnRequest, EventSender};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

const VALID_PERMISSION_MODES: &[&str] = &[
    "acceptEdits",
    "auto",
    "plan",
    "bypassPermissions",
    "default",
];

#[derive(Debug, Clone)]
pub struct ClaudeCliOptions {
    pub resume_session_id: Option<String>,
    pub permission_mode: String,
}

impl Default for ClaudeCliOptions {
    fn default() -> Self {
        Self {
            resume_session_id: None,
            permission_mode: "acceptEdits".into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClaudeTurnOutcome {
    pub external_session_id: Option<String>,
    pub model: Option<String>,
    pub saw_output: bool,
    pub saw_error: bool,
    pub resume_not_found: bool,
}

#[derive(Default)]
struct StreamParserState {
    streamed_text: bool,
    streamed_thinking: bool,
    tool_names: HashMap<String, String>,
    outcome: ClaudeTurnOutcome,
}

/// Returns true for sessions that run Anthropic's official native glibc Claude Code binary.
/// Legacy `"local_proot:*"` values from v0.3/v0.4 SQLite rows transparently upgrade to native.
pub fn is_native_claude_command(command: Option<&str>) -> bool {
    match command.map(str::trim) {
        None | Some("") | Some("native_glibc") | Some("claude") => true,
        Some(c) if c.starts_with("native_glibc:") => true,
        Some(c) if c.starts_with("local_proot:") => true,
        _ => false,
    }
}

/// Locates the native Claude Code wrapper or executable binary.
pub fn resolve_claude_binary(
    prefix_dir: Option<&Path>,
    extra_env: &[(String, String)],
) -> Option<PathBuf> {
    if let Some(prefix) = prefix_dir {
        let p_bin = prefix.join("bin/claude");
        if p_bin.exists() {
            return Some(p_bin);
        }
        let p_local = prefix.join("home/.local/bin/claude");
        if p_local.exists() {
            return Some(p_local);
        }
    }

    let home = extra_env
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("HOME").ok());
    if let Some(h) = home {
        let h_bin = PathBuf::from(h).join(".local/bin/claude");
        if h_bin.exists() {
            return Some(h_bin);
        }
    }

    let resolved = crate::acp::resolve_executable("claude", prefix_dir, extra_env);
    if resolved.exists() {
        Some(resolved)
    } else {
        None
    }
}

fn validate_permission_mode(raw: &str, auto_approve: bool) -> &'static str {
    let trimmed = raw.trim();
    if let Some(found) = VALID_PERMISSION_MODES.iter().copied().find(|m| *m == trimmed) {
        return found;
    }
    if auto_approve {
        "bypassPermissions"
    } else {
        "acceptEdits"
    }
}

fn is_auth_error_text(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("login")
        || low.contains("not logged in")
        || low.contains("oauth")
        || low.contains("credential")
        || low.contains("unauthorized")
        || low.contains("authentication")
        || low.contains("please run /login")
}

fn is_resume_not_found_text(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("no conversation found")
        || low.contains("session not found")
        || low.contains("could not find session")
        || low.contains("unknown session")
}

pub fn extract_tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => {
            let mut parts = Vec::new();
            for item in arr {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    parts.push(t.to_string());
                } else if let Some(s) = item.as_str() {
                    parts.push(s.to_string());
                }
            }
            parts.join("\n")
        }
        Some(other) => serde_json::to_string_pretty(other).unwrap_or_default(),
        None => String::new(),
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn parse_claude_stream_line(line: &str, st: &mut StreamParserState, ev_tx: &EventSender) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    let msg_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    match msg_type {
        "system" => {
            let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");
            if subtype == "init" {
                let sid = val
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty());
                let model = val
                    .get("model")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty());
                if sid.is_some() {
                    st.outcome.external_session_id = sid.clone();
                }
                if model.is_some() {
                    st.outcome.model = model.clone();
                }
                if sid.is_some() || model.is_some() {
                    let _ = ev_tx.send(AgentStreamEvent::SessionMeta {
                        external_session_id: sid,
                        model,
                    });
                }
            }
        }
        "stream_event" => {
            let Some(ev) = val.get("event") else { return };
            let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
            match ev_type {
                "message_start" => {
                    st.streamed_text = false;
                    st.streamed_thinking = false;
                }
                "content_block_delta" => {
                    let Some(delta) = ev.get("delta") else { return };
                    match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    st.streamed_text = true;
                                    st.outcome.saw_output = true;
                                    let _ = ev_tx.send(AgentStreamEvent::Text(text.to_string()));
                                }
                            }
                        }
                        "thinking_delta" => {
                            if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                                if !thinking.is_empty() {
                                    st.streamed_thinking = true;
                                    let _ =
                                        ev_tx.send(AgentStreamEvent::Thinking(thinking.to_string()));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        "assistant" => {
            let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            else {
                return;
            };
            for block in blocks {
                match block.get("type").and_then(Value::as_str).unwrap_or("") {
                    "thinking" => {
                        if !st.streamed_thinking {
                            if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                                if !thinking.is_empty() {
                                    let _ =
                                        ev_tx.send(AgentStreamEvent::Thinking(thinking.to_string()));
                                }
                            }
                        }
                    }
                    "text" => {
                        if !st.streamed_text {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    st.outcome.saw_output = true;
                                    let _ = ev_tx.send(AgentStreamEvent::Text(text.to_string()));
                                }
                            }
                        }
                    }
                    "tool_use" => {
                        let call_id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let tool_name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let args = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        st.tool_names.insert(call_id.clone(), tool_name.clone());
                        let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                            call_id,
                            tool_name,
                            args,
                        });
                    }
                    _ => {}
                }
            }
            // Reset dedup flags after the finalized assistant message block completes.
            st.streamed_text = false;
            st.streamed_thinking = false;
        }
        "user" => {
            let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            else {
                return;
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                    let call_id = block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let tool_name = st
                        .tool_names
                        .get(&call_id)
                        .cloned()
                        .unwrap_or_else(|| "tool".to_string());
                    let is_error = block
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let output = extract_tool_result_text(block.get("content"));
                    let _ = ev_tx.send(AgentStreamEvent::ToolResult {
                        call_id,
                        tool_name,
                        output,
                        is_error,
                    });
                }
            }
        }
        "result" => {
            if let Some(sid) = val
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                st.outcome.external_session_id = Some(sid.to_string());
                let _ = ev_tx.send(AgentStreamEvent::SessionMeta {
                    external_session_id: Some(sid.to_string()),
                    model: None,
                });
            }
            let is_error = val
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if is_error {
                let mut err_text = val
                    .get("result")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_default();
                if err_text.trim().is_empty() {
                    if let Some(errs) = val.get("errors").and_then(Value::as_array) {
                        err_text = errs
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("; ");
                    }
                }
                if err_text.trim().is_empty() {
                    err_text = "Claude Code returned an error.".to_string();
                }
                if is_resume_not_found_text(&err_text) {
                    st.outcome.resume_not_found = true;
                }
                if is_auth_error_text(&err_text) {
                    err_text.push_str(
                        " — Switch to Term tab and tap 'Claude TUI' to sign in via browser OAuth.",
                    );
                }
                st.outcome.saw_error = true;
                let _ = ev_tx.send(AgentStreamEvent::Error(err_text));
            } else if !st.outcome.saw_output {
                if let Some(res_text) = val.get("result").and_then(Value::as_str) {
                    if !res_text.is_empty() {
                        st.outcome.saw_output = true;
                        let _ = ev_tx.send(AgentStreamEvent::Text(res_text.to_string()));
                    }
                }
            }
            let _ = ev_tx.send(AgentStreamEvent::Finished);
        }
        _ => {}
    }
}

fn find_claude_credentials(
    prefix_dir: Option<&Path>,
    extra_env: &[(String, String)],
) -> bool {
    let mut candidates = Vec::new();
    if let Some((_, h)) = extra_env.iter().find(|(k, _)| k == "HOME") {
        candidates.push(PathBuf::from(h).join(".claude/.credentials.json"));
    }
    if let Some(prefix) = prefix_dir {
        candidates.push(prefix.join("home/.claude/.credentials.json"));
    }
    if let Ok(h) = std::env::var("HOME") {
        candidates.push(PathBuf::from(h).join(".claude/.credentials.json"));
    }
    candidates.into_iter().any(|p| p.exists())
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_mcp_config(req: &AgentTurnRequest) -> Option<TempFileGuard> {
    let ctl = req.saisoe_ctl_path.as_ref()?;
    if !ctl.exists() {
        return None;
    }
    let tmp_base = req
        .extra_env
        .iter()
        .find(|(k, _)| k == "TMPDIR")
        .map(|(_, v)| PathBuf::from(v))
        .unwrap_or_else(std::env::temp_dir);
    if std::fs::create_dir_all(&tmp_base).is_err() {
        return None;
    }
    let safe_sid: String = req
        .session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let cfg_path = tmp_base.join(format!("saisoe-mcp-{safe_sid}.json"));
    let cfg = json!({
        "mcpServers": {
            "saisoe": {
                "command": ctl.to_string_lossy(),
                "args": ["mcp"],
                "env": {
                    "SAISOE_DAEMON_URL": req.daemon_url,
                    "SAISOE_TOKEN": req.daemon_token,
                    "SAISOE_SESSION_ID": req.session_id
                }
            }
        }
    });
    if std::fs::write(&cfg_path, serde_json::to_string(&cfg).ok()?).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o600));
        }
        Some(TempFileGuard(cfg_path))
    } else {
        None
    }
}

/// Runs one streaming turn against Anthropic's official unmodified Claude Code CLI
/// (`-p --output-format stream-json --verbose --include-partial-messages`) with
/// session continuity (`--resume`), live delta streaming, and `saisoe-ctl mcp` tools.
pub async fn run_claude_cli_turn(
    req: &AgentTurnRequest,
    opts: ClaudeCliOptions,
    ev_tx: EventSender,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<ClaudeTurnOutcome> {
    let bin = resolve_claude_binary(req.prefix_dir.as_deref(), &req.extra_env).ok_or_else(|| {
        anyhow!(
            "Official Claude Code native binary is not installed yet. Open Settings -> Engines -> Native Claude Code to install glibc + Claude Code."
        )
    })?;

    let mut cmd = Command::new(&bin);
    cmd.current_dir(&req.worktree_path);
    cmd.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]);

    let perm_mode = validate_permission_mode(&opts.permission_mode, req.auto_approve);
    cmd.args(["--permission-mode", perm_mode]);

    if let Some(sid) = opts
        .resume_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.args(["--resume", sid]);
    }

    let model = req.model.trim();
    if !model.is_empty() && model != "default" {
        cmd.args(["--model", model]);
    }

    let preamble = req.system_preamble.trim();
    if !preamble.is_empty() {
        cmd.args(["--append-system-prompt", truncate_utf8(preamble, 6000)]);
    }

    let _mcp_guard = write_mcp_config(req);
    if let Some(guard) = &_mcp_guard {
        cmd.arg("--mcp-config").arg(&guard.0);
    }

    let has_oauth_creds = find_claude_credentials(req.prefix_dir.as_deref(), &req.extra_env);
    // The 9router preset authenticates with ANTHROPIC_AUTH_TOKEN; the plain
    // Anthropic API key must stay cleared so it cannot take over.
    let nine_router_active = req
        .extra_env
        .iter()
        .any(|(k, v)| k == "ANTHROPIC_AUTH_TOKEN" && !v.is_empty());
    for (k, v) in &req.extra_env {
        if (has_oauth_creds || nine_router_active) && k == "ANTHROPIC_API_KEY" {
            continue;
        }
        cmd.env(k, v);
    }
    // Protect user's Claude Pro/Max/Team OAuth subscription from accidental API key override.
    if has_oauth_creds || nine_router_active {
        cmd.env_remove("ANTHROPIC_API_KEY");
    }

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn native claude CLI ({})", bin.display()))?;

    if let Some(mut stdin) = child.stdin.take() {
        let prompt_bytes = req.prompt.as_bytes().to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&prompt_bytes).await;
            let _ = stdin.flush().await;
        });
    }

    let stderr_task = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 2048];
            while let Ok(n) = stderr.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                if buf.len() < 8192 {
                    let take = (8192 - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
            String::from_utf8_lossy(&buf).to_string()
        })
    });

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("missing stdout pipe from claude CLI"))?;
    let mut lines = BufReader::new(stdout).lines();
    let mut parser = StreamParserState::default();

    loop {
        tokio::select! {
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    let _ = child.kill().await;
                    let _ = ev_tx.send(AgentStreamEvent::Finished);
                    return Ok(parser.outcome);
                }
            }
            line_res = lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => parse_claude_stream_line(&line, &mut parser, &ev_tx),
                    Ok(None) => break,
                    Err(e) => {
                        let _ = ev_tx.send(AgentStreamEvent::Error(format!("read claude stream: {e}")));
                        parser.outcome.saw_error = true;
                        break;
                    }
                }
            }
        }
    }

    let status = child.wait().await?;
    let stderr_text = match stderr_task {
        Some(t) => t.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() && !parser.outcome.saw_output && !parser.outcome.saw_error {
        let trimmed = stderr_text.trim();
        if is_resume_not_found_text(trimmed) {
            parser.outcome.resume_not_found = true;
            return Ok(parser.outcome);
        }
        if is_auth_error_text(trimmed) {
            return Err(anyhow!(
                "{} — Switch to Term tab and tap 'Claude TUI' to sign in via browser OAuth.",
                if trimmed.is_empty() {
                    "Claude Code authentication required"
                } else {
                    trimmed
                }
            ));
        }
        return Err(anyhow!(
            "claude exited with {}{}",
            status,
            if trimmed.is_empty() {
                String::new()
            } else {
                format!(": {trimmed}")
            }
        ));
    }

    Ok(parser.outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::sync::mpsc;

    fn make_req(prefix: &Path, worktree: &Path, prompt: &str, extra_env: Vec<(String, String)>) -> AgentTurnRequest {
        AgentTurnRequest {
            session_id: "sess-test".into(),
            project_id: "proj-test".into(),
            worktree_path: worktree.to_path_buf(),
            project_root: worktree.to_path_buf(),
            prompt: prompt.into(),
            provider: "claude-bridge".into(),
            model: String::new(),
            command: Some("native_glibc".into()),
            system_preamble: String::new(),
            secrets: HashMap::new(),
            prefix_dir: Some(prefix.to_path_buf()),
            extra_env,
            daemon_url: "http://127.0.0.1:45207".into(),
            daemon_token: "tok".into(),
            saisoe_ctl_path: None,
            auto_approve: false,
            history: vec![],
            max_turns: 12,
            resume_session_id: None,
        }
    }

    #[test]
    fn parses_stream_json_sequence_without_duplicating_text() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut st = StreamParserState::default();
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"cid-42","model":"claude-opus-5-6"}"#,
            r#"{"type":"stream_event","event":{"type":"message_start"}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Plan first."}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Halo "}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"bro!"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Plan first."},{"type":"text","text":"Halo bro!"},{"type":"tool_use","id":"tu-1","name":"Read","input":{"file_path":"README.md"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","is_error":false,"content":[{"type":"text","text":"ok"}]}]}}"#,
            r#"{"type":"result","subtype":"success","session_id":"cid-42","is_error":false,"result":"Halo bro!"}"#,
        ];
        for l in lines {
            parse_claude_stream_line(l, &mut st, &tx);
        }
        drop(tx);

        let mut texts = String::new();
        let mut thoughts = String::new();
        let mut saw_tool_call = false;
        let mut saw_tool_result = false;
        let mut saw_meta = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentStreamEvent::Text(t) => texts.push_str(&t),
                AgentStreamEvent::Thinking(t) => thoughts.push_str(&t),
                AgentStreamEvent::ToolCall { tool_name, .. } => {
                    assert_eq!(tool_name, "Read");
                    saw_tool_call = true;
                }
                AgentStreamEvent::ToolResult { tool_name, output, .. } => {
                    assert_eq!(tool_name, "Read");
                    assert_eq!(output, "ok");
                    saw_tool_result = true;
                }
                AgentStreamEvent::SessionMeta { external_session_id, model } => {
                    if external_session_id.as_deref() == Some("cid-42")
                        && model.as_deref() == Some("claude-opus-5-6")
                    {
                        saw_meta = true;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(texts, "Halo bro!");
        assert_eq!(thoughts, "Plan first.");
        assert!(saw_tool_call);
        assert!(saw_tool_result);
        assert!(saw_meta);
        assert_eq!(st.outcome.external_session_id.as_deref(), Some("cid-42"));
    }

    #[test]
    fn handles_error_login_hint_and_malformed_lines() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut st = StreamParserState::default();
        parse_claude_stream_line("{not-json", &mut st, &tx);
        parse_claude_stream_line(r#"{"type":"unknown_future_event","x":1}"#, &mut st, &tx);
        parse_claude_stream_line(
            r#"{"type":"result","is_error":true,"result":"Please run /login — oauth required"}"#,
            &mut st,
            &tx,
        );
        let mut err = None;
        while let Ok(ev) = rx.try_recv() {
            if let AgentStreamEvent::Error(e) = ev {
                err = Some(e);
            }
        }
        let msg = err.expect("expected error event");
        assert!(msg.contains("Claude TUI"));
        assert!(st.outcome.saw_error);
    }

    #[tokio::test]
    async fn runs_mock_claude_subprocess_and_protects_oauth_subscription() {
        let dir = std::env::temp_dir().join(format!("saisoe-claude-cli-{}", uuid::Uuid::new_v4()));
        let prefix = dir.join("prefix");
        let bin_dir = prefix.join("bin");
        let creds_dir = prefix.join("home/.claude");
        let wt = dir.join("wt");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&creds_dir).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(creds_dir.join(".credentials.json"), "{}").unwrap();

        let mock = bin_dir.join("claude");
        let script = r#"#!/bin/sh
prompt="$(cat)"
args="$*"
echo '{"type":"system","subtype":"init","session_id":"mock-sid-1","model":"opus-test"}'
echo '{"type":"stream_event","event":{"type":"message_start"}}'
printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"prompt=%s|key=%s|args=%s"}}}\n' "$prompt" "${ANTHROPIC_API_KEY:-STRIPPED}" "$args"
echo '{"type":"result","subtype":"success","session_id":"mock-sid-1","is_error":false}'
"#;
        std::fs::write(&mock, script).unwrap();
        let mut perms = std::fs::metadata(&mock).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock, perms).unwrap();

        let env = vec![
            ("HOME".into(), prefix.join("home").to_string_lossy().to_string()),
            ("ANTHROPIC_API_KEY".into(), "sk-should-be-stripped".into()),
        ];
        let req = make_req(&prefix, &wt, "Halo", env);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let outcome = run_claude_cli_turn(
            &req,
            ClaudeCliOptions {
                resume_session_id: Some("prev-99".into()),
                permission_mode: "plan".into(),
            },
            tx,
            crx,
        )
        .await
        .unwrap();

        let mut out = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentStreamEvent::Text(t) = ev {
                out.push_str(&t);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(outcome.external_session_id.as_deref(), Some("mock-sid-1"));
        assert!(out.contains("prompt=Halo"), "got: {out}");
        assert!(out.contains("key=STRIPPED"), "got: {out}");
        assert!(out.contains("--output-format stream-json"), "got: {out}");
        assert!(out.contains("--verbose"), "got: {out}");
        assert!(out.contains("--include-partial-messages"), "got: {out}");
        assert!(out.contains("--resume prev-99"), "got: {out}");
        assert!(out.contains("--permission-mode plan"), "got: {out}");
    }

    #[tokio::test]
    async fn mcp_config_is_0600_and_cleaned_up_after_turn() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("saisoe-claude-mcp-{}", uuid::Uuid::new_v4()));
        let prefix = dir.join("prefix");
        let bin_dir = prefix.join("bin");
        let wt = dir.join("wt");
        let tmp_dir = dir.join("tmp");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let fake_ctl = bin_dir.join("saisoe-ctl");
        std::fs::write(&fake_ctl, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_ctl, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mock = bin_dir.join("claude");
        let script = r#"#!/bin/sh
mcp_path=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--mcp-config" ]; then mcp_path="$a"; fi
  prev="$a"
done
mode=""
if [ -n "$mcp_path" ] && [ -f "$mcp_path" ]; then
  mode="$(stat -c %a "$mcp_path" 2>/dev/null || echo unknown)"
fi
echo '{"type":"system","subtype":"init","session_id":"mcp-sid","model":"test"}'
printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"mode=%s|path=%s"}}}\n' "$mode" "$mcp_path"
echo '{"type":"result","subtype":"success","session_id":"mcp-sid","is_error":false}'
"#;
        std::fs::write(&mock, script).unwrap();
        std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = vec![("TMPDIR".into(), tmp_dir.to_string_lossy().to_string())];
        let mut req = make_req(&prefix, &wt, "Hi", env);
        req.session_id = "sid-mcp-clean".into();
        req.saisoe_ctl_path = Some(fake_ctl);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        run_claude_cli_turn(&req, ClaudeCliOptions::default(), tx, crx)
            .await
            .unwrap();

        let mut out = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentStreamEvent::Text(t) = ev {
                out.push_str(&t);
            }
        }
        let expected_path = tmp_dir.join("saisoe-mcp-sid-mcp-clean.json");
        assert!(out.contains("mode=600"), "expected 0600 perms, got: {out}");
        assert!(!expected_path.exists(), "temp MCP config should be deleted after turn");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
