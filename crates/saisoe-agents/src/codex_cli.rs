use crate::{AgentStreamEvent, AgentTurnRequest, EventSender};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

const VALID_SANDBOX_MODES: &[&str] = &["danger-full-access", "workspace-write", "read-only"];
const VALID_REASONING_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];

#[derive(Debug, Clone)]
pub struct CodexCliOptions {
    pub resume_session_id: Option<String>,
    pub sandbox_mode: String,
    pub reasoning_effort: Option<String>,
}

impl Default for CodexCliOptions {
    fn default() -> Self {
        Self {
            resume_session_id: None,
            sandbox_mode: "workspace-write".into(),
            reasoning_effort: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CodexTurnOutcome {
    pub external_session_id: Option<String>,
    pub model: Option<String>,
    pub saw_output: bool,
    pub saw_error: bool,
    pub resume_not_found: bool,
}

pub fn resolve_codex_binary(
    prefix_dir: Option<&Path>,
    extra_env: &[(String, String)],
) -> Option<PathBuf> {
    if let Some(prefix) = prefix_dir {
        let p_bin = prefix.join("bin/codex");
        if p_bin.exists() {
            return Some(p_bin);
        }
        let p_local = prefix.join("home/.local/bin/codex");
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
        let h_bin = PathBuf::from(h).join(".local/bin/codex");
        if h_bin.exists() {
            return Some(h_bin);
        }
    }

    let resolved = crate::acp::resolve_executable("codex", prefix_dir, extra_env);
    if resolved.exists() {
        Some(resolved)
    } else {
        None
    }
}

fn validate_sandbox_mode(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    VALID_SANDBOX_MODES
        .iter()
        .copied()
        .find(|m| *m == trimmed)
        .unwrap_or("workspace-write")
}

fn validate_effort(raw: Option<&str>) -> Option<&'static str> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    VALID_REASONING_EFFORTS
        .iter()
        .copied()
        .find(|e| *e == trimmed)
}

fn sanitize_thread_id(raw: &str) -> Option<String> {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean.is_empty() || clean == "default" {
        None
    } else {
        Some(clean)
    }
}

fn escape_toml_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn is_auth_error_text(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("401 unauthorized")
        || low.contains("missing bearer")
        || low.contains("not logged in")
        || low.contains("incorrect api key")
        || low.contains("invalid api key")
        || low.contains("authentication")
        || low.contains("unauthorized")
}

fn is_resume_not_found_text(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("thread not found")
        || low.contains("session not found")
        || low.contains("no saved session")
        || low.contains("unknown thread")
        || low.contains("could not find session")
        || low.contains("no conversation found")
}

fn has_codex_oauth_auth(extra_env: &[(String, String)], prefix_dir: Option<&Path>) -> bool {
    if let Some((_, codex_home)) = extra_env.iter().find(|(k, _)| k == "CODEX_HOME") {
        if Path::new(codex_home).join("auth.json").is_file() {
            return true;
        }
    }
    if let Some((_, home)) = extra_env.iter().find(|(k, _)| k == "HOME") {
        if Path::new(home).join(".codex/auth.json").is_file() {
            return true;
        }
    }
    if let Some(prefix) = prefix_dir {
        if prefix.join("home/.codex/auth.json").is_file() {
            return true;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if Path::new(&home).join(".codex/auth.json").is_file() {
            return true;
        }
    }
    false
}

fn extract_mcp_result_text(item: &Value) -> String {
    if let Some(err_msg) = item.pointer("/error/message").and_then(Value::as_str) {
        return err_msg.to_string();
    }
    if let Some(content) = item.pointer("/result/content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for c in content {
            if let Some(t) = c.get("text").and_then(Value::as_str) {
                parts.push(t.to_string());
            } else {
                parts.push(c.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(structured) = item.pointer("/result/structured_content") {
        if !structured.is_null() {
            return serde_json::to_string_pretty(structured).unwrap_or_else(|_| structured.to_string());
        }
    }
    String::new()
}

pub fn parse_codex_jsonl_line(
    line: &str,
    outcome: &mut CodexTurnOutcome,
    ev_tx: &EventSender,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    match ev_type {
        "thread.started" => {
            if let Some(tid) = val
                .get("thread_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                outcome.external_session_id = Some(tid.to_string());
                let _ = ev_tx.send(AgentStreamEvent::SessionMeta {
                    external_session_id: Some(tid.to_string()),
                    model: None,
                });
            }
        }
        "item.started" | "item.updated" => {
            let Some(item) = val.get("item") else { return };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("codex_item")
                .to_string();
            let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
            match itype {
                "command_execution" => {
                    let cmd = item.get("command").and_then(Value::as_str).unwrap_or("");
                    let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                        call_id: id,
                        tool_name: "bash".into(),
                        args: json!({ "command": cmd }),
                    });
                }
                "mcp_tool_call" => {
                    let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
                    let args = item.get("arguments").cloned().unwrap_or(json!({}));
                    let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                        call_id: id,
                        tool_name: format!("{server}/{tool}"),
                        args,
                    });
                }
                "web_search" => {
                    let query = item.get("query").and_then(Value::as_str).unwrap_or("");
                    let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                        call_id: id,
                        tool_name: "web_search".into(),
                        args: json!({ "query": query }),
                    });
                }
                "collab_tool_call" => {
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("collab");
                    let prompt = item.get("prompt").and_then(Value::as_str).unwrap_or("");
                    let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                        call_id: id,
                        tool_name: tool.to_string(),
                        args: json!({ "prompt": prompt }),
                    });
                }
                "tool_call" => {
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
                    let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                        call_id: id,
                        tool_name: tool.to_string(),
                        args: json!({}),
                    });
                }
                _ => {}
            }
        }
        "item.completed" => {
            let Some(item) = val.get("item") else { return };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("codex_item")
                .to_string();
            let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
            match itype {
                "agent_message" => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            outcome.saw_output = true;
                            let _ = ev_tx.send(AgentStreamEvent::Text(text.to_string()));
                        }
                    }
                }
                "reasoning" => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        if !text.trim().is_empty() {
                            let _ = ev_tx.send(AgentStreamEvent::Thinking(text.to_string()));
                        }
                    }
                }
                "command_execution" => {
                    let status = item.get("status").and_then(Value::as_str).unwrap_or("completed");
                    let exit_code = item.get("exit_code").and_then(Value::as_i64);
                    let mut out = item
                        .get("aggregated_output")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Some(code) = exit_code {
                        if code != 0 {
                            if !out.is_empty() && !out.ends_with('\n') {
                                out.push('\n');
                            }
                            out.push_str(&format!("[exit code {code}]"));
                        }
                    }
                    let is_error = status != "completed" || exit_code.unwrap_or(0) != 0;
                    let _ = ev_tx.send(AgentStreamEvent::ToolResult {
                        call_id: id,
                        tool_name: "bash".into(),
                        output: out,
                        is_error,
                    });
                }
                "file_change" => {
                    let status = item.get("status").and_then(Value::as_str).unwrap_or("completed");
                    let mut lines = Vec::new();
                    if let Some(changes) = item.get("changes").and_then(Value::as_array) {
                        for ch in changes {
                            let kind = ch.get("kind").and_then(Value::as_str).unwrap_or("update");
                            let path = ch.get("path").and_then(Value::as_str).unwrap_or("file");
                            lines.push(format!("{kind} {path}"));
                        }
                    }
                    let summary = lines.join("\n");
                    let _ = ev_tx.send(AgentStreamEvent::ToolCall {
                        call_id: id.clone(),
                        tool_name: "file_change".into(),
                        args: json!({ "changes": lines }),
                    });
                    let _ = ev_tx.send(AgentStreamEvent::ToolResult {
                        call_id: id,
                        tool_name: "file_change".into(),
                        output: summary,
                        is_error: status != "completed",
                    });
                }
                "mcp_tool_call" => {
                    let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
                    let status = item.get("status").and_then(Value::as_str).unwrap_or("completed");
                    let is_error = status == "failed" || item.get("error").map(|e| !e.is_null()).unwrap_or(false);
                    let output = extract_mcp_result_text(item);
                    let _ = ev_tx.send(AgentStreamEvent::ToolResult {
                        call_id: id,
                        tool_name: format!("{server}/{tool}"),
                        output,
                        is_error,
                    });
                }
                "web_search" => {
                    let query = item.get("query").and_then(Value::as_str).unwrap_or("");
                    let count = item
                        .get("results")
                        .and_then(Value::as_array)
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let output = if count > 0 {
                        format!("{query} ({count} results)")
                    } else {
                        query.to_string()
                    };
                    let _ = ev_tx.send(AgentStreamEvent::ToolResult {
                        call_id: id,
                        tool_name: "web_search".into(),
                        output,
                        is_error: false,
                    });
                }
                "todo_list" => {
                    if let Some(items) = item.get("items").and_then(Value::as_array) {
                        let mut lines = Vec::new();
                        for it in items {
                            let text = it.get("text").and_then(Value::as_str).unwrap_or("").trim();
                            if text.is_empty() {
                                continue;
                            }
                            let done = it.get("completed").and_then(Value::as_bool).unwrap_or(false);
                            lines.push(format!("- [{}] {text}", if done { "x" } else { " " }));
                        }
                        if !lines.is_empty() {
                            let _ = ev_tx.send(AgentStreamEvent::Notice {
                                level: "info".into(),
                                text: format!("**Plan**\n{}", lines.join("\n")),
                            });
                        }
                    }
                }
                "error" => {
                    if let Some(msg) = item.get("message").and_then(Value::as_str) {
                        let _ = ev_tx.send(AgentStreamEvent::Notice {
                            level: "warn".into(),
                            text: msg.to_string(),
                        });
                    }
                }
                _ => {}
            }
        }
        "error" => {
            if let Some(msg) = val.get("message").and_then(Value::as_str) {
                if is_resume_not_found_text(msg) {
                    outcome.resume_not_found = true;
                }
                let _ = ev_tx.send(AgentStreamEvent::Notice {
                    level: "warn".into(),
                    text: msg.to_string(),
                });
            }
        }
        "turn.failed" => {
            outcome.saw_error = true;
            let msg = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Codex turn failed");
            if is_resume_not_found_text(msg) {
                outcome.resume_not_found = true;
            }
            let rendered = if is_auth_error_text(msg) {
                format!(
                    "{msg}\nOpen Term and run 'codex login' (or 'codex login --device-auth'), or add OPENAI_API_KEY in Settings -> Providers."
                )
            } else {
                msg.to_string()
            };
            let _ = ev_tx.send(AgentStreamEvent::Error(rendered));
        }
        _ => {}
    }
}

pub fn build_codex_exec_args(
    req: &AgentTurnRequest,
    opts: &CodexCliOptions,
) -> Vec<String> {
    let sandbox = validate_sandbox_mode(&opts.sandbox_mode);
    let mut args = vec![
        "exec".to_string(),
        "--skip-git-repo-check".to_string(),
        "--sandbox".to_string(),
        sandbox.to_string(),
    ];

    if !req.model.trim().is_empty() && req.model.trim() != "default" {
        args.push("-m".to_string());
        args.push(req.model.trim().to_string());
    }

    if let Some(eff) = validate_effort(opts.reasoning_effort.as_deref()) {
        args.push("-c".to_string());
        args.push(format!("model_reasoning_effort=\"{eff}\""));
    }

    if let Some(ctl) = &req.saisoe_ctl_path {
        let ctl_escaped = escape_toml_string(&ctl.to_string_lossy());
        let url_escaped = escape_toml_string(&req.daemon_url);
        let sid_escaped = escape_toml_string(&req.session_id);
        let tok_escaped = escape_toml_string(&req.daemon_token);
        args.push("-c".to_string());
        args.push(format!("mcp_servers.saisoe.command=\"{ctl_escaped}\""));
        args.push("-c".to_string());
        args.push("mcp_servers.saisoe.args=[\"mcp\"]".to_string());
        args.push("-c".to_string());
        args.push(format!(
            "mcp_servers.saisoe.env={{SAISOE_DAEMON_URL=\"{url_escaped}\",SAISOE_SESSION_ID=\"{sid_escaped}\",SAISOE_TOKEN=\"{tok_escaped}\"}}"
        ));
    }

    if let Some(tid) = opts.resume_session_id.as_deref().and_then(sanitize_thread_id) {
        args.push("resume".to_string());
        args.push("--json".to_string());
        args.push(tid);
        args.push("-".to_string());
    } else {
        args.push("--json".to_string());
        args.push("-".to_string());
    }

    args
}

pub async fn run_codex_cli_turn(
    req: &AgentTurnRequest,
    opts: CodexCliOptions,
    ev_tx: EventSender,
    mut cancel: watch::Receiver<bool>,
) -> Result<CodexTurnOutcome> {
    let Some(bin) = resolve_codex_binary(req.prefix_dir.as_deref(), &req.extra_env) else {
        return Err(anyhow!(
            "Codex CLI is not installed yet. Open Settings -> Engines -> Codex CLI to download the official static ARM64 binary."
        ));
    };

    let args = build_codex_exec_args(req, &opts);
    let mut cmd = Command::new(&bin);
    cmd.args(&args)
        .current_dir(&req.worktree_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let oauth_present = has_codex_oauth_auth(&req.extra_env, req.prefix_dir.as_deref());
    // With the 9router preset active the nine_router provider reads its key
    // from NINEROUTER_API_KEY; OpenAI keys must not take over.
    let nine_router_active = req
        .extra_env
        .iter()
        .any(|(k, v)| k == "NINEROUTER_API_KEY" && !v.is_empty());
    for (k, v) in &req.extra_env {
        if (oauth_present || nine_router_active) && (k == "OPENAI_API_KEY" || k == "CODEX_API_KEY") {
            continue;
        }
        if !v.is_empty() {
            cmd.env(k, v);
        }
    }
    if oauth_present || nine_router_active {
        cmd.env_remove("OPENAI_API_KEY");
        cmd.env_remove("CODEX_API_KEY");
    } else if let Some(key) = req.secrets.get("OPENAI_API_KEY").filter(|v| !v.is_empty()) {
        cmd.env("OPENAI_API_KEY", key);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to launch Codex CLI at {}", bin.display()))?;

    let mut prompt_text = String::new();
    if opts.resume_session_id.is_none() && !req.system_preamble.trim().is_empty() {
        prompt_text.push_str(req.system_preamble.trim());
        prompt_text.push_str("\n\n---\n\n");
    }
    prompt_text.push_str(&req.prompt);

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt_text.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("failed to capture Codex CLI stdout"))?;
    let stderr = child.stderr.take();

    let ev_tx_err = ev_tx.clone();
    let stderr_task = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut banner_model: Option<String> = None;
        if let Some(se) = stderr {
            let mut lines = BufReader::new(se).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let t = line.trim();
                if banner_model.is_none() {
                    if let Some(m) = t.strip_prefix("model:") {
                        let m_clean = m.trim();
                        if !m_clean.is_empty() {
                            banner_model = Some(m_clean.to_string());
                            let _ = ev_tx_err.send(AgentStreamEvent::SessionMeta {
                                external_session_id: None,
                                model: Some(m_clean.to_string()),
                            });
                        }
                    }
                }
                if !t.is_empty() {
                    if tail.len() >= 25 {
                        tail.remove(0);
                    }
                    tail.push(t.to_string());
                }
            }
        }
        (tail.join("\n"), banner_model)
    });

    let mut outcome = CodexTurnOutcome::default();
    let mut stdout_lines = BufReader::new(stdout).lines();

    loop {
        let maybe_line = tokio::select! {
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    let _ = child.kill().await;
                    let _ = stderr_task.await;
                    return Ok(outcome);
                }
                continue;
            }
            res = stdout_lines.next_line() => res?
        };
        let Some(line) = maybe_line else {
            break;
        };
        parse_codex_jsonl_line(&line, &mut outcome, &ev_tx);
    }

    let status = child.wait().await?;
    let (stderr_tail, banner_model) = stderr_task.await.unwrap_or_default();
    if outcome.model.is_none() {
        outcome.model = banner_model;
    }

    if !status.success() && !outcome.saw_error {
        let combined = stderr_tail.trim();
        if is_resume_not_found_text(combined) {
            outcome.resume_not_found = true;
            return Ok(outcome);
        }
        if is_auth_error_text(combined) {
            return Err(anyhow!(
                "Codex CLI authentication required. Open Term and run 'codex login' (or 'codex login --device-auth'), or add OPENAI_API_KEY in Settings -> Providers.\n{combined}"
            ));
        }
        if !combined.is_empty() {
            return Err(anyhow!("Codex CLI exited with {status}: {combined}"));
        }
        return Err(anyhow!("Codex CLI exited with {status}"));
    }

    let _ = ev_tx.send(AgentStreamEvent::Finished);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::sync::mpsc;

    fn make_req(prefix: &Path, worktree: &Path) -> AgentTurnRequest {
        let mut secrets = HashMap::new();
        secrets.insert("OPENAI_API_KEY".into(), "sk-test-should-strip".into());
        AgentTurnRequest {
            session_id: "s-codex".into(),
            project_id: "p1".into(),
            worktree_path: worktree.to_path_buf(),
            project_root: worktree.to_path_buf(),
            prompt: "Run checks".into(),
            provider: "codex".into(),
            model: "gpt-5.3-codex".into(),
            command: None,
            system_preamble: "Board context".into(),
            secrets,
            prefix_dir: Some(prefix.to_path_buf()),
            extra_env: vec![
                ("HOME".into(), prefix.join("home").to_string_lossy().to_string()),
                ("OPENAI_API_KEY".into(), "sk-test-should-strip".into()),
            ],
            daemon_url: "http://127.0.0.1:45207".into(),
            daemon_token: "tok123".into(),
            saisoe_ctl_path: Some(PathBuf::from("/usr/bin/saisoe-ctl")),
            auto_approve: false,
            resume_session_id: None,
            history: vec![],
            max_turns: 4,
        }
    }

    #[test]
    fn parses_codex_exec_jsonl_events() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut outcome = CodexTurnOutcome::default();

        let lines = [
            r#"{"type":"thread.started","thread_id":"thr_01abc"}"#,
            r#"{"type":"item.completed","item":{"id":"r1","type":"reasoning","text":"Checking repo"}}"#,
            r#"{"type":"item.started","item":{"id":"c1","type":"command_execution","command":"ls -la","status":"in_progress"}}"#,
            r#"{"type":"item.completed","item":{"id":"c1","type":"command_execution","command":"ls -la","aggregated_output":"Cargo.toml\n","exit_code":0,"status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"id":"f1","type":"file_change","changes":[{"path":"src/main.rs","kind":"update"}],"status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"id":"m1","type":"mcp_tool_call","server":"saisoe","tool":"read_board","status":"completed","result":{"content":[{"type":"text","text":"BOARD OK"}]}}}"#,
            r#"{"type":"item.completed","item":{"id":"t1","type":"todo_list","items":[{"text":"Verify build","completed":true}]}}"#,
            r#"{"type":"item.completed","item":{"id":"a1","type":"agent_message","text":"All green."}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":2}}"#,
        ];
        for l in lines {
            parse_codex_jsonl_line(l, &mut outcome, &tx);
        }

        assert_eq!(outcome.external_session_id.as_deref(), Some("thr_01abc"));
        assert!(outcome.saw_output);
        assert!(!outcome.saw_error);

        let mut saw_text = false;
        let mut saw_think = false;
        let mut saw_cmd_res = false;
        let mut saw_file_change = false;
        let mut saw_mcp = false;
        let mut saw_todo = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentStreamEvent::Text(t) if t == "All green." => saw_text = true,
                AgentStreamEvent::Thinking(t) if t.contains("Checking repo") => saw_think = true,
                AgentStreamEvent::ToolResult { call_id, output, is_error, .. }
                    if call_id == "c1" && output.contains("Cargo.toml") && !is_error =>
                {
                    saw_cmd_res = true
                }
                AgentStreamEvent::ToolResult { call_id, output, .. }
                    if call_id == "f1" && output.contains("update src/main.rs") =>
                {
                    saw_file_change = true
                }
                AgentStreamEvent::ToolResult { call_id, output, .. }
                    if call_id == "m1" && output == "BOARD OK" =>
                {
                    saw_mcp = true
                }
                AgentStreamEvent::Notice { text, .. } if text.contains("- [x] Verify build") => {
                    saw_todo = true
                }
                _ => {}
            }
        }
        assert!(saw_text && saw_think && saw_cmd_res && saw_file_change && saw_mcp && saw_todo);

        // Auth error hint in turn.failed
        parse_codex_jsonl_line(
            r#"{"type":"turn.failed","error":{"message":"unexpected status 401 Unauthorized"}}"#,
            &mut outcome,
            &tx,
        );
        assert!(outcome.saw_error);
        let mut saw_login_hint = false;
        while let Ok(ev) = rx.try_recv() {
            if let AgentStreamEvent::Error(e) = ev {
                if e.contains("codex login") {
                    saw_login_hint = true;
                }
            }
        }
        assert!(saw_login_hint);
    }

    #[tokio::test]
    async fn runs_mock_codex_subprocess_and_protects_oauth_auth_json() {
        use std::os::unix::fs::PermissionsExt;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!(
            "saisoe-codex-test-{}-{nanos}",
            std::process::id()
        ));
        let prefix = tmp_root.join("prefix");
        let worktree = tmp_root.join("repo");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("home/.codex")).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(prefix.join("home/.codex/auth.json"), r#"{"tokens":{"ok":true}}"#).unwrap();

        let mock_codex = prefix.join("bin/codex");
        let script = r#"#!/usr/bin/env python3
import json, os, sys
prompt = sys.stdin.read()
print("model: gpt-5.3-codex", file=sys.stderr, flush=True)
print(json.dumps({"type": "thread.started", "thread_id": "thr-mock-99"}), flush=True)
args = " ".join(sys.argv[1:])
key = os.environ.get("OPENAI_API_KEY", "UNSET")
print(json.dumps({
    "type": "item.completed",
    "item": {
        "id": "m1",
        "type": "agent_message",
        "text": f"args=[{args}] key=[{key}] prompt=[{prompt}]"
    }
}), flush=True)
print(json.dumps({"type": "turn.completed", "usage": {"input_tokens": 1, "cached_input_tokens": 0, "output_tokens": 1, "reasoning_output_tokens": 0}}), flush=True)
"#;
        std::fs::write(&mock_codex, script).unwrap();
        let mut perms = std::fs::metadata(&mock_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_codex, perms).unwrap();

        let req = make_req(&prefix, &worktree);
        let opts = CodexCliOptions {
            resume_session_id: Some("thr-prev-12".into()),
            sandbox_mode: "workspace-write".into(),
            reasoning_effort: Some("high".into()),
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let outcome = run_codex_cli_turn(&req, opts, tx, crx).await.unwrap();
        let _ = std::fs::remove_dir_all(&tmp_root);
        assert_eq!(outcome.external_session_id.as_deref(), Some("thr-mock-99"));
        assert_eq!(outcome.model.as_deref(), Some("gpt-5.3-codex"));

        let mut text = String::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentStreamEvent::Text(t) = ev {
                text.push_str(&t);
            }
        }
        assert!(text.contains("--json"), "got: {text}");
        assert!(text.contains("resume"), "got: {text}");
        assert!(text.contains("thr-prev-12"), "got: {text}");
        assert!(text.contains("mcp_servers.saisoe.command"), "got: {text}");
        assert!(text.contains("model_reasoning_effort=\"high\""), "got: {text}");
        assert!(text.contains("key=[UNSET]"), "must strip OPENAI_API_KEY when auth.json exists: {text}");
        assert!(text.contains("prompt=[Run checks]"), "got: {text}");
    }
}
