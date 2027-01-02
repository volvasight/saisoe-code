use crate::{AgentStreamEvent, AgentTurnRequest, EventSender, ToolExecutor};
use anyhow::{anyhow, Result};
use saisoe_core::SessionStatus;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "read_file",
            "description": "Read a UTF-8 text file inside the active Git worktree.",
            "parameters": {
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Relative path from worktree root." } },
                "required": ["path"]
            }
        }),
        json!({
            "name": "write_file",
            "description": "Write or create a file inside the active Git worktree.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }
        }),
        json!({
            "name": "edit_file",
            "description": "Replace an exact unique string inside a file.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" }
                },
                "required": ["path", "old_text", "new_text"]
            }
        }),
        json!({
            "name": "list_files",
            "description": "List files and directories inside the active Git worktree.",
            "parameters": {
                "type": "object",
                "properties": { "max_depth": { "type": "integer", "default": 4 } }
            }
        }),
        json!({
            "name": "search_text",
            "description": "Search for a regex or literal string across files in the worktree.",
            "parameters": {
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }
        }),
        json!({
            "name": "run_shell",
            "description": "Execute a shell command in the active worktree (subject to user approval).",
            "parameters": {
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            }
        }),
        json!({
            "name": "saisoe_session_list",
            "description": "List all connected agent sessions in the current project.",
            "parameters": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "saisoe_session_read",
            "description": "Read recent events from another connected session.",
            "parameters": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "limit": { "type": "integer", "default": 20 },
                    "messages_only": { "type": "boolean", "default": false },
                    "max_tool_chars": { "type": "integer", "default": 2000 }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "saisoe_spawn_worker",
            "description": "Spawn a parallel child worker agent session (optionally in a new isolated Git worktree).",
            "parameters": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "agent_kind": { "type": "string", "description": "direct_llm | open_code_acp | claude_bridge | agy_cli | codex_cli | pty_terminal" },
                    "provider": { "type": "string" },
                    "model": { "type": "string" },
                    "branch": { "type": "string" },
                    "create_worktree": { "type": "boolean", "default": true },
                    "task_prompt": { "type": "string" }
                },
                "required": ["title", "task_prompt"]
            }
        }),
        json!({
            "name": "saisoe_handoff",
            "description": "Hand off the current task with a structured Context Packet to another agent/model.",
            "parameters": {
                "type": "object",
                "properties": {
                    "target_agent_kind": { "type": "string" },
                    "target_provider": { "type": "string" },
                    "target_model": { "type": "string" },
                    "goal": { "type": "string" },
                    "summary": { "type": "string" },
                    "decisions": { "type": "array", "items": { "type": "string" } },
                    "next_instructions": { "type": "string" },
                    "include_diff": { "type": "boolean", "default": true }
                },
                "required": ["target_agent_kind", "goal", "summary", "next_instructions"]
            }
        }),
        json!({
            "name": "saisoe_send_message",
            "description": "Send a coordination message to another agent session.",
            "parameters": {
                "type": "object",
                "properties": {
                    "to_session_id": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["to_session_id", "content"]
            }
        }),
        json!({
            "name": "saisoe_wait",
            "description": "Wait until child/target sessions finish or need approval.",
            "parameters": {
                "type": "object",
                "properties": {
                    "session_ids": { "type": "array", "items": { "type": "string" } },
                    "timeout_secs": { "type": "integer", "default": 120 }
                },
                "required": ["session_ids"]
            }
        }),
        json!({
            "name": "saisoe_board_read",
            "description": "Read a shared Markdown document from .saisoe/context/ (PLAN.md, DECISIONS.md, BOARD.md).",
            "parameters": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }
        }),
        json!({
            "name": "saisoe_board_write",
            "description": "Write or update a shared Markdown document in .saisoe/context/.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["name", "content"]
            }
        }),
    ]
}

#[derive(Debug, Clone)]
struct LlmToolCall {
    id: String,
    name: String,
    args: Value,
}

#[derive(Debug, Clone)]
struct LlmResponse {
    thinking: Option<String>,
    text: String,
    tool_calls: Vec<LlmToolCall>,
}

/// Per-request timeout. Local inference (offline GGUF through the
/// daemon proxy, combo modes that may fall back to it, or a local
/// Ollama) on a phone can take minutes for prompt processing alone,
/// so it gets 30 minutes. Pure cloud providers keep 180 s.
pub fn request_timeout(
    provider: &str,
    secrets: &std::collections::HashMap<String, String>,
) -> std::time::Duration {
    let mode = secrets
        .get("OFFLINE_GGUF_MODE")
        .map(|v| v.trim())
        .unwrap_or("nine");
    let local_route = provider == "ollama"
        || (matches!(provider, "9router" | "nine_router" | "nine-router")
            && matches!(mode, "offline" | "combo" | "combo_offline"));
    if local_route {
        std::time::Duration::from_secs(30 * 60)
    } else {
        std::time::Duration::from_secs(180)
    }
}

/// Clean one-line API error: prefer the provider's `error.message`
/// (the daemon proxy already translates llama-server context
/// overflow into a clear Indonesian message) over dumping raw JSON.
pub fn api_error_message(provider: &str, status: reqwest::StatusCode, body: &Value) -> String {
    if let Some(message) = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .filter(|m| !m.trim().is_empty())
    {
        return format!("{provider} API error ({status}): {message}");
    }
    format!("{provider} API error ({status}): {body}")
}

pub async fn run_direct_llm_turn(
    req: &AgentTurnRequest,
    events: EventSender,
    executor: Arc<dyn ToolExecutor>,
    cancel: watch::Receiver<bool>,
) -> Result<()> {
    let provider = req.provider.to_ascii_lowercase();
    let max_turns = req.max_turns.clamp(1, 32);
    let client = reqwest::Client::builder()
        .timeout(request_timeout(&provider, &req.secrets))
        .build()?;

    let _ = events.send(AgentStreamEvent::Status(SessionStatus::Working));

    let system_prompt = if req.system_preamble.trim().is_empty() {
        crate::build_default_system_prompt(&req.session_id, &req.worktree_path)
    } else {
        req.system_preamble.clone()
    };

    // Normalized transcript across turns for OpenAI-compatible, Anthropic, and Gemini calls.
    let mut anthropic_msgs: Vec<Value> = req
        .history
        .iter()
        .map(|h| json!({ "role": h.role, "content": h.text }))
        .collect();
    anthropic_msgs.push(json!({ "role": "user", "content": req.prompt }));

    let mut openai_msgs: Vec<Value> = vec![json!({ "role": "system", "content": system_prompt })];
    for h in &req.history {
        openai_msgs.push(json!({ "role": h.role, "content": h.text }));
    }
    openai_msgs.push(json!({ "role": "user", "content": req.prompt }));

    let mut gemini_contents: Vec<Value> = req
        .history
        .iter()
        .map(|h| {
            json!({
                "role": if h.role == "assistant" { "model" } else { "user" },
                "parts": [{ "text": h.text }]
            })
        })
        .collect();
    gemini_contents.push(json!({
        "role": "user",
        "parts": [{ "text": req.prompt }]
    }));

    let tools = tool_definitions();

    for turn_idx in 0..max_turns {
        if *cancel.borrow() {
            return Err(anyhow!("turn cancelled by user"));
        }

        let resp = match provider.as_str() {
            "anthropic" | "claude" => {
                call_anthropic(&client, req, &system_prompt, &anthropic_msgs, &tools).await?
            }
            "gemini" | "google" => {
                call_gemini(&client, req, &system_prompt, &gemini_contents, &tools).await?
            }
            "mock" => call_mock(turn_idx, &req.prompt),
            "openai" | "openrouter" | "ollama" | "9router" | "nine_router" | "nine-router" | _ => {
                call_openai_compat(&client, &provider, req, &openai_msgs, &tools).await?
            }
        };

        if let Some(th) = resp.thinking.filter(|s| !s.is_empty()) {
            let _ = events.send(AgentStreamEvent::Thinking(th));
        }
        if !resp.text.is_empty() {
            let _ = events.send(AgentStreamEvent::Text(resp.text.clone()));
        }

        if resp.tool_calls.is_empty() {
            let _ = events.send(AgentStreamEvent::Status(SessionStatus::Done));
            let _ = events.send(AgentStreamEvent::Finished);
            return Ok(());
        }

        // Execute each tool call and feed results back to the model transcript.
        let mut anthropic_assistant_blocks = Vec::new();
        if !resp.text.is_empty() {
            anthropic_assistant_blocks.push(json!({ "type": "text", "text": resp.text }));
        }
        let mut anthropic_tool_results = Vec::new();

        let mut openai_tool_calls = Vec::new();
        let mut openai_tool_msgs = Vec::new();

        let mut gemini_model_parts = Vec::new();
        if !resp.text.is_empty() {
            gemini_model_parts.push(json!({ "text": resp.text }));
        }
        let mut gemini_result_parts = Vec::new();

        for tc in &resp.tool_calls {
            if *cancel.borrow() {
                return Err(anyhow!("turn cancelled by user"));
            }
            let _ = events.send(AgentStreamEvent::ToolCall {
                call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                args: tc.args.clone(),
            });

            let res = executor
                .execute_tool(&req.session_id, &tc.name, tc.args.clone(), cancel.clone())
                .await;

            let _ = events.send(AgentStreamEvent::ToolResult {
                call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                output: res.output.clone(),
                is_error: res.is_error,
            });

            anthropic_assistant_blocks.push(json!({
                "type": "tool_use",
                "id": tc.id,
                "name": tc.name,
                "input": tc.args
            }));
            anthropic_tool_results.push(json!({
                "type": "tool_result",
                "tool_use_id": tc.id,
                "content": res.output,
                "is_error": res.is_error
            }));

            openai_tool_calls.push(json!({
                "id": tc.id,
                "type": "function",
                "function": {
                    "name": tc.name,
                    "arguments": serde_json::to_string(&tc.args).unwrap_or_else(|_| "{}".into())
                }
            }));
            openai_tool_msgs.push(json!({
                "role": "tool",
                "tool_call_id": tc.id,
                "content": res.output
            }));

            gemini_model_parts.push(json!({
                "functionCall": { "name": tc.name, "args": tc.args }
            }));
            gemini_result_parts.push(json!({
                "functionResponse": {
                    "name": tc.name,
                    "response": { "output": res.output, "is_error": res.is_error }
                }
            }));
        }

        anthropic_msgs.push(json!({ "role": "assistant", "content": anthropic_assistant_blocks }));
        anthropic_msgs.push(json!({ "role": "user", "content": anthropic_tool_results }));

        openai_msgs.push(json!({
            "role": "assistant",
            "content": if resp.text.is_empty() { Value::Null } else { json!(resp.text) },
            "tool_calls": openai_tool_calls
        }));
        openai_msgs.extend(openai_tool_msgs);

        gemini_contents.push(json!({ "role": "model", "parts": gemini_model_parts }));
        gemini_contents.push(json!({ "role": "user", "parts": gemini_result_parts }));
    }

    let _ = events.send(AgentStreamEvent::Notice {
        level: "warn".into(),
        text: format!("Reached max tool-calling turns ({max_turns})."),
    });
    let _ = events.send(AgentStreamEvent::Status(SessionStatus::Done));
    let _ = events.send(AgentStreamEvent::Finished);
    Ok(())
}

fn call_mock(turn_idx: usize, prompt: &str) -> LlmResponse {
    if turn_idx == 0 && prompt.contains("TEST_TOOL:") {
        return LlmResponse {
            thinking: Some("Mock planner inspecting workspace board.".into()),
            text: "Checking the shared board first.".into(),
            tool_calls: vec![LlmToolCall {
                id: "mock-call-1".into(),
                name: "saisoe_board_read".into(),
                args: json!({ "name": "BOARD.md" }),
            }],
        };
    }
    LlmResponse {
        thinking: Some("Mock synthesis complete.".into()),
        text: format!("Mock response for: {}", prompt.chars().take(120).collect::<String>()),
        tool_calls: vec![],
    }
}

async fn call_anthropic(
    client: &reqwest::Client,
    req: &AgentTurnRequest,
    system_prompt: &str,
    messages: &[Value],
    tools: &[Value],
) -> Result<LlmResponse> {
    let api_key = req
        .secrets
        .get("ANTHROPIC_API_KEY")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!("ANTHROPIC_API_KEY is not configured. Add it in Settings -> AI Providers.")
        })?;
    let base_url = req
        .secrets
        .get("ANTHROPIC_BASE_URL")
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| "https://api.anthropic.com".to_string());
    let model = if req.model.is_empty() {
        "claude-sonnet-4-5"
    } else {
        req.model.as_str()
    };

    let anth_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t["name"],
                "description": t["description"],
                "input_schema": t["parameters"]
            })
        })
        .collect();

    let body = json!({
        "model": model,
        "max_tokens": 4096,
        "system": system_prompt,
        "messages": messages,
        "tools": anth_tools
    });

    let resp = client
        .post(format!("{base_url}/v1/messages"))
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await?;

    let status = resp.status();
    let json: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!(api_error_message("Anthropic", status, &json)));
    }

    let mut thinking = String::new();
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = json.get("content").and_then(Value::as_array) {
        for b in blocks {
            match b.get("type").and_then(Value::as_str).unwrap_or("") {
                "thinking" => {
                    if let Some(t) = b.get("thinking").and_then(Value::as_str) {
                        thinking.push_str(t);
                    }
                }
                "text" => {
                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                        text.push_str(t);
                    }
                }
                "tool_use" => {
                    tool_calls.push(LlmToolCall {
                        id: b
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("call")
                            .to_string(),
                        name: b
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        args: b.get("input").cloned().unwrap_or(json!({})),
                    });
                }
                _ => {}
            }
        }
    }

    Ok(LlmResponse {
        thinking: if thinking.is_empty() { None } else { Some(thinking) },
        text,
        tool_calls,
    })
}

async fn call_gemini(
    client: &reqwest::Client,
    req: &AgentTurnRequest,
    system_prompt: &str,
    contents: &[Value],
    tools: &[Value],
) -> Result<LlmResponse> {
    let api_key = req
        .secrets
        .get("GEMINI_API_KEY")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!("GEMINI_API_KEY is not configured. Add it in Settings -> AI Providers.")
        })?;
    let model = if req.model.is_empty() {
        "gemini-2.5-flash"
    } else {
        req.model.as_str()
    };

    let func_decls: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t["name"],
                "description": t["description"],
                "parameters": t["parameters"]
            })
        })
        .collect();

    let body = json!({
        "systemInstruction": { "parts": [{ "text": system_prompt }] },
        "contents": contents,
        "tools": [{ "functionDeclarations": func_decls }]
    });

    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    );
    let resp = client.post(url).json(&body).send().await?;
    let status = resp.status();
    let json: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!(api_error_message("Gemini", status, &json)));
    }

    let mut text = String::new();
    let mut thinking = String::new();
    let mut tool_calls = Vec::new();
    if let Some(parts) = json
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for p in parts {
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                if p.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                    thinking.push_str(t);
                } else {
                    text.push_str(t);
                }
            }
            if let Some(fc) = p.get("functionCall") {
                tool_calls.push(LlmToolCall {
                    id: format!("gem-{}", Uuid::new_v4().simple()),
                    name: fc
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    args: fc.get("args").cloned().unwrap_or(json!({})),
                });
            }
        }
    }

    Ok(LlmResponse {
        thinking: if thinking.is_empty() { None } else { Some(thinking) },
        text,
        tool_calls,
    })
}

/// Direct API routing for the 9router provider: follows the Settings ->
/// Models routing mode through the daemon proxy, exactly like engines.
/// Returns (base_url, api_key, model_override) when the proxy must be
/// used (NVIDIA backup, offline, or combo), else None for a direct
/// 9router call. Offline-only needs no 9router preset at all: the
/// per-install offline key authorizes at the proxy.
pub fn direct_proxy_route(
    secrets: &std::collections::HashMap<String, String>,
    daemon_url: &str,
) -> Option<(String, String, Option<String>)> {
    if daemon_url.trim().is_empty() {
        return None;
    }
    let mode = secrets
        .get("OFFLINE_GGUF_MODE")
        .map(|v| v.trim())
        .filter(|m| matches!(*m, "offline" | "combo" | "combo_offline"))
        .unwrap_or("nine");
    let nvidia_backup = secrets
        .get("NVIDIA_API_KEYS")
        .is_some_and(|v| !v.trim().is_empty())
        && secrets
            .get("NVIDIA_MODEL")
            .is_some_and(|v| !v.trim().is_empty());
    if mode == "nine" && !nvidia_backup {
        return None;
    }
    let base = format!("{}/proxy/v1", daemon_url.trim_end_matches('/'));
    let nine_key = secrets
        .get("NINEROUTER_API_KEY")
        .cloned()
        .unwrap_or_default();
    let offline_key = secrets
        .get("OFFLINE_GGUF_API_KEY")
        .cloned()
        .unwrap_or_default();
    let key = if mode == "offline" || nine_key.trim().is_empty() {
        offline_key
    } else {
        nine_key
    };
    let model_override = if mode == "offline" {
        secrets
            .get("OFFLINE_GGUF_MODEL")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    Some((base, key, model_override))
}

async fn call_openai_compat(
    client: &reqwest::Client,
    provider: &str,
    req: &AgentTurnRequest,
    messages: &[Value],
    tools: &[Value],
) -> Result<LlmResponse> {
    let is_nine_router = matches!(provider, "9router" | "nine_router" | "nine-router");
    let (default_base, key_name, default_model) = match provider {
        "openrouter" => (
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
            "deepseek/deepseek-chat",
        ),
        "ollama" => (
            "http://127.0.0.1:11434/v1",
            "OLLAMA_API_KEY",
            "qwen2.5-coder:7b",
        ),
        _ if is_nine_router => ("", "NINEROUTER_API_KEY", ""),
        _ => (
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
            "gpt-4.1-mini",
        ),
    };

    // Direct API follows the routing mode (9router / offline / combo)
    // through the daemon proxy, same as engines. Offline-only works
    // without any 9router preset.
    let proxy_route = if is_nine_router {
        direct_proxy_route(&req.secrets, &req.daemon_url)
    } else {
        None
    };
    let base_url = if let Some((base, _, _)) = &proxy_route {
        base.clone()
    } else if is_nine_router {
        let raw = req
            .secrets
            .get("NINEROUTER_BASE_URL")
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                anyhow!("9router is not configured. Add its address, key and model in Settings -> 9router.")
            })?;
        let root = saisoe_core::nine_router::canonicalize_nine_router_root(raw)
            .map_err(|e| anyhow!("9router address is invalid: {e}"))?;
        format!("{root}/v1")
    } else if provider == "ollama" {
        // OLLAMA_BASE_URL is the current setting; OLLAMA_HOST is the legacy
        // name the UI used to write. Both may be a bare host or a full /v1 URL.
        let raw = req
            .secrets
            .get("OLLAMA_BASE_URL")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                req.secrets
                    .get("OLLAMA_HOST")
                    .filter(|s| !s.trim().is_empty())
            });
        match raw {
            Some(raw) => normalize_ollama_base_url(raw),
            None => default_base.to_string(),
        }
    } else {
        default_base.to_string()
    };

    let api_key = match &proxy_route {
        Some((_, key, _)) if !key.trim().is_empty() => key.clone(),
        _ => req.secrets.get(key_name).cloned().unwrap_or_default(),
    };
    if provider != "ollama" && api_key.is_empty() {
        return Err(anyhow!(
            "{key_name} is not configured. Add it in Settings -> AI Providers."
        ));
    }

    let offline_model_override = proxy_route
        .as_ref()
        .and_then(|(_, _, m)| m.as_deref());
    let preset_model = if let Some(model) = offline_model_override {
        Some(model)
    } else if is_nine_router {
        req.secrets
            .get("NINEROUTER_MODEL")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let model = if !req.model.trim().is_empty() && req.model.trim() != "default" {
        req.model.trim()
    } else if let Some(model) = preset_model {
        model
    } else if !default_model.is_empty() {
        default_model
    } else {
        return Err(anyhow!(
            "No 9router model/combo configured. Set the default model in Settings -> 9router."
        ));
    };

    let oai_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["parameters"]
                }
            })
        })
        .collect();

    let body = json!({
        "model": model,
        "messages": messages,
        "tools": oai_tools
    });

    let mut builder = client
        .post(format!("{base_url}/chat/completions"))
        .json(&body);
    if !api_key.is_empty() {
        builder = builder.bearer_auth(api_key);
    }

    let resp = builder.send().await?;
    let status = resp.status();
    let json: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!(api_error_message(provider, status, &json)));
    }

    let msg = json
        .pointer("/choices/0/message")
        .ok_or_else(|| anyhow!("invalid response from {provider}: {json}"))?;

    let text = msg
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let thinking = msg
        .get("reasoning_content")
        .or_else(|| msg.get("reasoning"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let mut tool_calls = Vec::new();
    if let Some(arr) = msg.get("tool_calls").and_then(Value::as_array) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_string();
            let name = item
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args_str = item
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let args: Value = serde_json::from_str(args_str).unwrap_or(json!({}));
            tool_calls.push(LlmToolCall { id, name, args });
        }
    }

    Ok(LlmResponse {
        thinking,
        text,
        tool_calls,
    })
}

/// Normalises an Ollama address from Settings to an OpenAI-compatible base
/// URL: adds `http://` to a bare host and `/v1` when no API path is present.
pub fn normalize_ollama_base_url(raw: &str) -> String {
    let mut url = raw.trim().trim_end_matches('/').to_string();
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    if url.ends_with("/v1") {
        url
    } else if url.ends_with("/chat/completions") {
        url.trim_end_matches("/chat/completions").to_string()
    } else {
        format!("{url}/v1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolExecutionResult;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use tokio::sync::mpsc;

    #[test]
    fn direct_api_follows_routing_mode() {
        let daemon = "http://127.0.0.1:45207";
        let mut secrets = HashMap::new();
        // nine + no NVIDIA: direct 9router call, no proxy.
        assert!(direct_proxy_route(&secrets, daemon).is_none());
        // nine + NVIDIA backup: proxy (existing behaviour).
        secrets.insert("NVIDIA_API_KEYS".into(), "configured".into());
        secrets.insert("NVIDIA_MODEL".into(), "meta/llama".into());
        secrets.insert("NINEROUTER_API_KEY".into(), "nine-key".into());
        let (base, key, model) = direct_proxy_route(&secrets, daemon).unwrap();
        assert_eq!(base, "http://127.0.0.1:45207/proxy/v1");
        assert_eq!(key, "nine-key");
        assert!(model.is_none());
        // offline: proxy with offline key + offline model, no 9router preset needed.
        secrets.clear();
        secrets.insert("OFFLINE_GGUF_MODE".into(), "offline".into());
        secrets.insert("OFFLINE_GGUF_MODEL".into(), "qwen.gguf".into());
        secrets.insert("OFFLINE_GGUF_API_KEY".into(), "random-per-install".into());
        let (base, key, model) = direct_proxy_route(&secrets, daemon).unwrap();
        assert_eq!(base, "http://127.0.0.1:45207/proxy/v1");
        assert_eq!(key, "random-per-install");
        assert_eq!(model.as_deref(), Some("qwen.gguf"));
        // combo: proxy, 9router key, combo model (proxy falls back offline).
        secrets.insert("OFFLINE_GGUF_MODE".into(), "combo".into());
        secrets.insert("NINEROUTER_API_KEY".into(), "nine-key".into());
        let (_, key, model) = direct_proxy_route(&secrets, daemon).unwrap();
        assert_eq!(key, "nine-key");
        assert!(model.is_none());
        // No daemon URL: never proxy.
        assert!(direct_proxy_route(&secrets, "").is_none());
    }

    struct MockExec;
    #[async_trait]
    impl ToolExecutor for MockExec {
        async fn execute_tool(
            &self,
            _sid: &str,
            name: &str,
            _args: Value,
            _cancel: watch::Receiver<bool>,
        ) -> ToolExecutionResult {
            assert_eq!(name, "saisoe_board_read");
            ToolExecutionResult {
                output: "# Shared Board\nTask A ready".into(),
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

    #[test]
    fn timeout_long_only_for_local_routes() {
        let mut secrets = HashMap::new();
        // Cloud providers keep 180 s.
        assert_eq!(request_timeout("anthropic", &secrets).as_secs(), 180);
        assert_eq!(request_timeout("9router", &secrets).as_secs(), 180);
        // Offline/combo through the proxy may wait on phone inference.
        for mode in ["offline", "combo", "combo_offline"] {
            secrets.insert("OFFLINE_GGUF_MODE".into(), mode.into());
            assert_eq!(
                request_timeout("9router", &secrets).as_secs(),
                30 * 60,
                "{mode}"
            );
            // ...but a pure cloud provider is not loosened by the mode.
            assert_eq!(request_timeout("openai", &secrets).as_secs(), 180, "{mode}");
        }
        assert_eq!(
            request_timeout("ollama", &HashMap::new()).as_secs(),
            30 * 60
        );
    }

    #[test]
    fn api_error_prefers_clean_message() {
        let body = json!({"error": {"message": "Konteks model lokal kepanjangan: request butuh 8507 token", "type": "api_error"}});
        let msg = api_error_message("9router", reqwest::StatusCode::BAD_REQUEST, &body);
        assert!(msg.contains("8507 token"));
        assert!(!msg.contains("api_error"));
        let raw = api_error_message(
            "9router",
            reqwest::StatusCode::BAD_GATEWAY,
            &json!({"x": 1}),
        );
        assert!(raw.contains("\"x\""));
    }

    #[test]
    fn ollama_base_url_normalisation() {
        assert_eq!(
            normalize_ollama_base_url("127.0.0.1:11434"),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            normalize_ollama_base_url("http://127.0.0.1:11434/"),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            normalize_ollama_base_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            normalize_ollama_base_url("https://ollama.example.com/v1/chat/completions"),
            "https://ollama.example.com/v1"
        );
    }

    #[tokio::test]
    async fn direct_llm_mock_executes_tool_loop() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        let req = AgentTurnRequest {
            session_id: "s1".into(),
            project_id: "p1".into(),
            worktree_path: PathBuf::from("/tmp"),
            project_root: PathBuf::from("/tmp"),
            prompt: "TEST_TOOL: check board".into(),
            provider: "mock".into(),
            model: "mock-v1".into(),
            command: None,
            system_preamble: String::new(),
            secrets: HashMap::new(),
            prefix_dir: None,
            extra_env: vec![],
            daemon_url: "http://127.0.0.1:1".into(),
            daemon_token: "tok".into(),
            saisoe_ctl_path: None,
            auto_approve: true,
            history: vec![],
            max_turns: 4,
            resume_session_id: None,
        };
        run_direct_llm_turn(&req, tx, Arc::new(MockExec), crx)
            .await
            .unwrap();
        let mut saw_tool_call = false;
        let mut saw_tool_res = false;
        let mut saw_done = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentStreamEvent::ToolCall { tool_name, .. } if tool_name == "saisoe_board_read" => {
                    saw_tool_call = true;
                }
                AgentStreamEvent::ToolResult { output, .. } if output.contains("Task A ready") => {
                    saw_tool_res = true;
                }
                AgentStreamEvent::Finished => saw_done = true,
                _ => {}
            }
        }
        assert!(saw_tool_call && saw_tool_res && saw_done);
    }
}
