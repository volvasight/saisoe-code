//! Muse Code headless driver: `muse exec --json` emits JSONL envelopes
//! (`run.output.delta`, `run.terminal.completed`, ...). Routing and the
//! Android sandbox flag are injected by the `muse` wrapper; this driver only
//! adds exec/session/prompt flags. Not yet proven on a phone.

use crate::acp::{resolve_executable, split_command};
use crate::{AgentStreamEvent, AgentTurnRequest, EventSender};
use anyhow::{anyhow, Context, Result};
use saisoe_core::SessionStatus;
use serde_json::Value;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

#[derive(Debug, Clone, Default)]
pub struct MuseCliOptions {
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MuseCliOutcome {
    pub external_session_id: Option<String>,
}

#[derive(Debug, Default)]
pub struct MuseParseState {
    pub session_id: Option<String>,
    pub streamed_any: bool,
    pub saw_error: bool,
    pub error_text: String,
}

pub fn parse_muse_stream_line(line: &str, state: &mut MuseParseState) -> Vec<AgentStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let val: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();

    if let Some(stream) = val.get("stream") {
        if stream.get("kind").and_then(Value::as_str) == Some("session") {
            if let Some(sid) = stream
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let s = sid.trim().to_string();
                if state.session_id.as_deref() != Some(s.as_str()) {
                    state.session_id = Some(s.clone());
                    out.push(AgentStreamEvent::SessionMeta {
                        external_session_id: Some(s),
                        model: None,
                    });
                }
            }
        }
    }

    let payload_type = val
        .get("payload_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let payload = val.get("payload").cloned().unwrap_or(Value::Null);
    match payload_type {
        "run.output.delta" => {
            if let Some(txt) = payload
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                state.streamed_any = true;
                out.push(AgentStreamEvent::Text(txt.to_string()));
            }
        }
        "run.terminal.completed" => {
            if !state.streamed_any {
                if let Some(txt) = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    state.streamed_any = true;
                    out.push(AgentStreamEvent::Text(txt.to_string()));
                }
            }
        }
        "run.terminal.failed" | "run.error" | "error" => {
            state.saw_error = true;
            if let Some(msg) = payload
                .get("message")
                .or_else(|| payload.get("error"))
                .or_else(|| payload.get("text"))
                .and_then(Value::as_str)
            {
                state.error_text = msg.to_string();
            }
        }
        _ => {}
    }
    out
}

pub async fn run_muse_cli_turn(
    req: &AgentTurnRequest,
    opts: MuseCliOptions,
    events: EventSender,
    mut cancel: watch::Receiver<bool>,
) -> Result<MuseCliOutcome> {
    let _ = events.send(AgentStreamEvent::Status(SessionStatus::Working));

    let cmd_str = req
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "native_glibc")
        .unwrap_or("muse");
    let parts = split_command(cmd_str);
    let bin = parts.first().map(String::as_str).unwrap_or("muse");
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
    // Prompt goes through a file: stdin is reserved for --api-key-stdin.
    // Daemon temp_dir() is /tmp on Android (not writable); use prefix tmp.
    let prompt_dir = req
        .prefix_dir
        .as_ref()
        .map(|p| p.join("tmp"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&prompt_dir);
    let prompt_file = prompt_dir.join(format!(
        "saisoe-muse-prompt-{}-{}.txt",
        std::process::id(),
        req.session_id.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    ));
    std::fs::write(&prompt_file, &effective_prompt)
        .with_context(|| format!("write {}", prompt_file.display()))?;

    let mut cmd = Command::new(&resolved);
    cmd.args(&prefix_args)
        .args(["exec", "--json", "--trust-workspace"])
        .arg("--workspace")
        .arg(&req.worktree_path);
    if req.auto_approve {
        cmd.arg("--disable-approval");
    }
    if let Some(sid) = opts
        .resume_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
    {
        cmd.arg("--session-id").arg(sid);
    }
    if !req.model.trim().is_empty() && req.model.trim() != "default" {
        cmd.arg("--model").arg(req.model.trim());
    }
    cmd.arg("--prompt-file").arg(&prompt_file);

    cmd.current_dir(&req.worktree_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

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

    let spawn = cmd.spawn();
    let mut child = match spawn {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_file(&prompt_file);
            return Err(e).with_context(|| {
                format!(
                    "Failed to launch Muse Code (`{}`). Install Muse Code in Settings -> Engines.",
                    resolved.display()
                )
            });
        }
    };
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

    let mut state = MuseParseState::default();
    let mut lines = BufReader::new(stdout).lines();
    loop {
        tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    let _ = child.kill().await;
                    break;
                }
            }
            line = lines.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        for ev in parse_muse_stream_line(&line, &mut state) {
                            let _ = events.send(ev);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }
    }
    let status = child.wait().await.ok();
    let _ = stderr_task.await;
    let _ = std::fs::remove_file(&prompt_file);

    if state.saw_error && !state.error_text.is_empty() {
        return Err(anyhow!("Muse Code error: {}", state.error_text));
    }
    if !state.streamed_any {
        if let Some(status) = status {
            if !status.success() {
                let stderr_text = stderr_buf
                    .lock()
                    .map(|b| b.trim().to_string())
                    .unwrap_or_default();
                let sigsys = status.to_string().contains("signal: 31")
                    || status.to_string().contains("SIGSYS");
                return Err(anyhow!(
                    "Muse Code exited with {status}{}{}",
                    if stderr_text.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr_text}")
                    },
                    if sigsys {
                        ". Android's app seccomp filter killed the static Linux binary (SIGSYS: a syscall bionic never issues, e.g. rseq/openat2, traps instead of returning ENOSYS). --disable-sandbox was sent; this is a binary/Android limit, not a login problem. With the 9router preset on no Meta login is needed; other engines remain usable."
                    } else {
                        ""
                    }
                ));
            }
        }
    }
    Ok(MuseCliOutcome {
        external_session_id: state.session_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_msp_envelopes() {
        let mut state = MuseParseState::default();
        let evs = parse_muse_stream_line(
            r#"{"stream":{"kind":"session","id":"sess-1"},"sequence":1,"payload_type":"run.output.delta","payload":{"text":"Hel"}}"#,
            &mut state,
        );
        assert_eq!(state.session_id.as_deref(), Some("sess-1"));
        assert!(evs.iter().any(|e| matches!(e, AgentStreamEvent::Text(t) if t == "Hel")));
        let evs = parse_muse_stream_line(
            r#"{"payload_type":"run.terminal.completed","payload":{"text":"Hello","terminal":true}}"#,
            &mut state,
        );
        // Already streamed, terminal text must not duplicate.
        assert!(evs.is_empty());
        assert!(parse_muse_stream_line("not json", &mut state).is_empty());
    }
}
