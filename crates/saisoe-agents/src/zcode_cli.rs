use crate::acp::{resolve_executable, split_command};
use crate::{AgentStreamEvent, AgentTurnRequest, EventSender};
use anyhow::{anyhow, Context, Result};
use saisoe_core::SessionStatus;
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

#[derive(Debug, Clone, Default)]
pub struct ZCodeCliOptions {
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ZCodeCliOutcome {
    pub external_session_id: Option<String>,
    pub resume_not_found: bool,
}

#[derive(Debug, Default)]
pub struct ZCodeParseState {
    pub session_id: Option<String>,
    pub streamed_any: bool,
    pub saw_error: bool,
    pub error_text: String,
}

pub fn parse_zcode_stream_line(line: &str, state: &mut ZCodeParseState) -> Vec<AgentStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let val: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();

    if let Some(sid) = val
        .get("sessionId")
        .or_else(|| val.get("session_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let s = sid.trim().to_string();
        if state.session_id.as_deref() != Some(s.as_str()) {
            state.session_id = Some(s.clone());
            out.push(AgentStreamEvent::SessionMeta {
                external_session_id: Some(s),
                model: val.get("model").and_then(Value::as_str).map(String::from),
            });
        }
    }

    match ev_type {
        "model.streaming" | "assistant.delta" | "text" | "text_delta" => {
            if let Some(txt) = val
                .get("text")
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("content"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                state.streamed_any = true;
                out.push(AgentStreamEvent::Text(txt.to_string()));
            }
        }
        "thinking" | "model.thinking" | "reasoning" | "thinking_delta" => {
            if let Some(txt) = val
                .get("text")
                .or_else(|| val.get("delta"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                out.push(AgentStreamEvent::Thinking(txt.to_string()));
            }
        }
        "tool.call" | "tool_call" => {
            let call_id = val
                .get("callId")
                .or_else(|| val.get("call_id"))
                .or_else(|| val.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("zcode-tool")
                .to_string();
            let tool_name = val
                .get("toolName")
                .or_else(|| val.get("tool_name"))
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let args = val
                .get("args")
                .or_else(|| val.get("input"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            out.push(AgentStreamEvent::ToolCall {
                call_id,
                tool_name,
                args,
            });
        }
        "tool.result" | "tool_result" => {
            let call_id = val
                .get("callId")
                .or_else(|| val.get("call_id"))
                .or_else(|| val.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("zcode-tool")
                .to_string();
            let tool_name = val
                .get("toolName")
                .or_else(|| val.get("tool_name"))
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let output = val
                .get("output")
                .or_else(|| val.get("result"))
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_default();
            let is_error = val
                .get("isError")
                .or_else(|| val.get("is_error"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out.push(AgentStreamEvent::ToolResult {
                call_id,
                tool_name,
                output,
                is_error,
            });
        }
        "result" => {
            if !state.streamed_any {
                if let Some(resp) = val.get("response").and_then(Value::as_str) {
                    if !resp.is_empty() {
                        state.streamed_any = true;
                        out.push(AgentStreamEvent::Text(resp.to_string()));
                    }
                }
            }
        }
        "error" | "turn.failed" => {
            let msg = val
                .get("error")
                .or_else(|| val.get("message"))
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_else(|| trimmed.to_string());
            state.saw_error = true;
            state.error_text = msg.clone();
            out.push(AgentStreamEvent::Error(msg));
        }
        _ => {}
    }

    out
}

fn looks_like_resume_not_found(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("session not found")
        || lower.contains("no session found")
        || lower.contains("unknown session")
        || (lower.contains("resume") && lower.contains("not found"))
}

fn looks_like_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("unauthorized")
        || lower.contains("not logged in")
        || lower.contains("api key")
        || lower.contains("authentication")
        || lower.contains("401")
}

pub async fn run_zcode_cli_turn(
    req: &AgentTurnRequest,
    opts: ZCodeCliOptions,
    events: EventSender,
    mut cancel: watch::Receiver<bool>,
) -> Result<ZCodeCliOutcome> {
    let _ = events.send(AgentStreamEvent::Status(SessionStatus::Working));

    let cmd_str = req
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("zcode");
    let parts = split_command(cmd_str);
    let bin = parts.first().map(String::as_str).unwrap_or("zcode");
    let prefix_args: Vec<String> = if parts.len() > 1 {
        parts[1..].to_vec()
    } else {
        Vec::new()
    };
    let resolved = resolve_executable(bin, req.prefix_dir.as_deref(), &req.extra_env);

    let effective_prompt = if opts.resume_session_id.is_none() && !req.system_preamble.trim().is_empty()
    {
        format!("{}\n\n---\n\n{}", req.system_preamble.trim(), req.prompt)
    } else {
        req.prompt.clone()
    };

    let mut cmd = Command::new(&resolved);
    cmd.args(&prefix_args)
        .args(["--output-format", "stream-json"])
        .arg("--cwd")
        .arg(&req.worktree_path);
    if let Some(sid) = opts
        .resume_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
    {
        cmd.arg("--resume").arg(sid);
    }
    cmd.arg("--prompt").arg(&effective_prompt);

    cmd.current_dir(&req.worktree_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // Secrets first, then the daemon-built environment (derived values win).
    for (k, v) in &req.secrets {
        if !v.is_empty() {
            cmd.env(k, v);
        }
    }
    for (k, v) in &req.extra_env {
        if !v.is_empty() {
            cmd.env(k, v);
        }
    }
    cmd.env("SAISOE_DAEMON_URL", &req.daemon_url)
        .env("SAISOE_TOKEN", &req.daemon_token)
        .env("SAISOE_SESSION_ID", &req.session_id);

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to launch ZCode CLI (`{}`). Install ZCode in Settings -> Engines.",
            resolved.display()
        )
    })?;

    let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("missing stderr"))?;

    let stderr_buf = Arc::new(Mutex::new(String::new()));
    let stderr_buf_c = Arc::clone(&stderr_buf);
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut buf) = stderr_buf_c.lock() {
                if buf.len() < 8192 {
                    buf.push_str(&line);
                    buf.push('\n');
                }
            }
        }
    });

    let mut state = ZCodeParseState::default();
    let mut lines = BufReader::new(stdout).lines();
    let mut cancelled = false;

    loop {
        tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    cancelled = true;
                    let _ = child.kill().await;
                    break;
                }
            }
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        for ev in parse_zcode_stream_line(&line, &mut state) {
                            let _ = events.send(ev);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }
    }

    let status = child.wait().await.context("wait for ZCode CLI")?;
    let _ = stderr_task.await;
    let err_text = stderr_buf
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();
    let combined = format!("{}\n{}", state.error_text, err_text);

    if cancelled {
        let _ = events.send(AgentStreamEvent::Finished);
        return Ok(ZCodeCliOutcome {
            external_session_id: state.session_id,
            resume_not_found: false,
        });
    }

    if !status.success() || state.saw_error {
        if opts.resume_session_id.is_some() && looks_like_resume_not_found(&combined) {
            return Ok(ZCodeCliOutcome {
                external_session_id: None,
                resume_not_found: true,
            });
        }
        if looks_like_auth_error(&combined) {
            return Err(anyhow!(
                "ZCode authentication required. Open Terminal and run 'zcode login', or add ZHIPU_API_KEY in Settings -> Engines.\n{}",
                combined.trim()
            ));
        }
        if !state.saw_error {
            return Err(anyhow!(
                "ZCode CLI exited with {status}{}",
                if err_text.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", err_text.trim())
                }
            ));
        }
    }

    let _ = events.send(AgentStreamEvent::Status(SessionStatus::Done));
    let _ = events.send(AgentStreamEvent::Finished);
    Ok(ZCodeCliOutcome {
        external_session_id: state.session_id,
        resume_not_found: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::sync::mpsc;

    #[test]
    fn parses_zcode_stream_json_events_and_summary() {
        let mut st = ZCodeParseState::default();
        let e1 = parse_zcode_stream_line(
            r#"{"id":"evt-1","type":"model.streaming","text":"hello "}"#,
            &mut st,
        );
        assert!(matches!(&e1[0], AgentStreamEvent::Text(t) if t == "hello "));

        let e2 = parse_zcode_stream_line(
            r#"{"type":"result","response":"hello world","sessionId":"zc-123","eventCount":2}"#,
            &mut st,
        );
        assert!(matches!(
            &e2[0],
            AgentStreamEvent::SessionMeta {
                external_session_id: Some(sid),
                ..
            } if sid == "zc-123"
        ));
        // Since text was already streamed, result summary must not duplicate Text.
        assert!(!e2.iter().any(|e| matches!(e, AgentStreamEvent::Text(_))));

        // Without streaming chunks, result.response should emit Text.
        let mut st2 = ZCodeParseState::default();
        let e3 = parse_zcode_stream_line(
            r#"{"type":"result","response":"only summary","sessionId":"zc-456"}"#,
            &mut st2,
        );
        assert!(e3.iter().any(|e| matches!(e, AgentStreamEvent::Text(t) if t == "only summary")));
    }

    #[tokio::test]
    async fn runs_mock_zcode_subprocess_and_captures_session_id() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!(
            "saisoe-zcode-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_root).unwrap();
        let bin = tmp_root.join("mock-zcode");
        let script = r#"#!/bin/sh
echo '{"type":"model.streaming","text":"ZCode reply: '"$*"'"}'
echo '{"type":"result","response":"ignored duplicate","sessionId":"zc-sess-99","eventCount":1}'
"#;
        std::fs::write(&bin, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let req = AgentTurnRequest {
            session_id: "s1".into(),
            project_id: "p1".into(),
            worktree_path: tmp_root.clone(),
            project_root: tmp_root.clone(),
            prompt: "ping".into(),
            provider: "zcode".into(),
            model: String::new(),
            command: Some(bin.to_string_lossy().to_string()),
            system_preamble: String::new(),
            secrets: HashMap::new(),
            prefix_dir: None,
            extra_env: Vec::new(),
            daemon_url: "http://127.0.0.1:1".into(),
            daemon_token: "tok".into(),
            saisoe_ctl_path: None,
            auto_approve: false,
            history: Vec::new(),
            max_turns: 4,
            resume_session_id: None,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let outcome = run_zcode_cli_turn(&req, ZCodeCliOptions::default(), tx, crx)
            .await
            .unwrap();
        assert_eq!(outcome.external_session_id.as_deref(), Some("zc-sess-99"));
        assert!(!outcome.resume_not_found);

        let mut text = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentStreamEvent::Text(t) = ev {
                text.push_str(&t);
            }
        }
        assert!(text.contains("--output-format stream-json"));
        assert!(text.contains("ZCode reply:"));
        let _ = std::fs::remove_dir_all(&tmp_root);
    }
}
