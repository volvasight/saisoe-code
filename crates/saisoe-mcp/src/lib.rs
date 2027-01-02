use anyhow::{anyhow, Result};
use serde_json::{json, Value};

#[derive(Clone)]
pub struct DaemonClient {
    pub base_url: String,
    pub token: String,
    pub session_id: String,
    /// Whether SAISOE_DAEMON_URL was actually in the environment
    /// (vs the loopback default) — diagnostics presence only.
    daemon_url_present: bool,
    /// SAISOE_ENGINE label from the spawning engine, if it passed
    /// one through (the daemon allowlists it; never free text).
    engine: Option<String>,
    http: reqwest::Client,
}

impl DaemonClient {
    pub fn from_env() -> Self {
        let daemon_url = std::env::var("SAISOE_DAEMON_URL").ok();
        let base_url = daemon_url
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:45207".to_string())
            .trim_end_matches('/')
            .to_string();
        let token = std::env::var("SAISOE_TOKEN").unwrap_or_default();
        let session_id = std::env::var("SAISOE_SESSION_ID").unwrap_or_default();
        let mut client = Self::new(base_url, token, session_id);
        client.daemon_url_present = daemon_url.is_some_and(|v| !v.trim().is_empty());
        client.engine = std::env::var("SAISOE_ENGINE").ok();
        client
    }

    pub fn new(base_url: String, token: String, session_id: String) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            session_id,
            daemon_url_present: true,
            engine: None,
            http: reqwest::Client::new(),
        }
    }

    /// AGY browser diagnostics (tahap 5): tell the daemon whether
    /// SAISOE_TOKEN reached this saisoe-ctl process — presence
    /// booleans only, never the token/session values. Sent even
    /// when the token is empty (that is exactly the failure being
    /// diagnosed; the daemon marks such reports unverified and
    /// throttles them). Best effort with a short timeout: a dead
    /// daemon must not stall MCP startup.
    fn startup_diagnostics_payload(&self) -> Value {
        json!({
            "token_present": !self.token.trim().is_empty(),
            "session_id_present": !self.session_id.trim().is_empty(),
            "daemon_url_present": self.daemon_url_present,
            "engine": self.engine,
        })
    }

    pub async fn report_startup_diagnostics(&self) {
        let payload = self.startup_diagnostics_payload();
        let mut req = self
            .http
            .post(format!("{}/api/diagnostics/agy/saisoe-ctl", self.base_url))
            .timeout(std::time::Duration::from_secs(2))
            .json(&payload);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let _ = req.send().await;
    }

    async fn get_json(&self, path: &str) -> Result<Value> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.http.get(&url);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("HTTP {status} from GET {path}: {body}"));
        }
        Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!({ "raw": body })))
    }

    async fn post_json(&self, path: &str, payload: Value) -> Result<Value> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.http.post(&url).json(&payload);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("HTTP {status} from POST {path}: {body}"));
        }
        Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!({ "raw": body })))
    }

    async fn put_json(&self, path: &str, payload: Value) -> Result<Value> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.http.put(&url).json(&payload);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("HTTP {status} from PUT {path}: {body}"));
        }
        Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!({ "raw": body })))
    }

    async fn current_session(&self) -> Result<Value> {
        if self.session_id.is_empty() {
            return Err(anyhow!("SAISOE_SESSION_ID is not set"));
        }
        self.get_json(&format!("/api/sessions/{}", self.session_id))
            .await
    }

    pub async fn call_tool(&self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "saisoe_session_list" => {
                let project_id = args
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(String::from);
                let path = match project_id {
                    Some(pid) if !pid.is_empty() => format!("/api/sessions?project_id={pid}"),
                    _ => "/api/sessions".to_string(),
                };
                self.get_json(&path).await
            }
            "saisoe_session_read" => {
                let sid = args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing session_id"))?;
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20);
                let messages_only = args.get("messages_only").and_then(Value::as_bool);
                let messages_only = messages_only.unwrap_or(false);
                let max_chars = args.get("max_tool_chars").and_then(Value::as_u64);
                let max_chars = max_chars.unwrap_or(2000);
                self.get_json(&format!(
                    "/api/sessions/{sid}/events?limit={limit}&messages_only={messages_only}&max_tool_chars={max_chars}"
                ))
                .await
            }
            "saisoe_spawn_worker" => {
                let sid = args
                    .get("parent_session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.session_id);
                if sid.is_empty() {
                    return Err(anyhow!("missing parent_session_id / SAISOE_SESSION_ID"));
                }
                self.post_json(&format!("/api/sessions/{sid}/spawn-worker"), args.clone())
                    .await
            }
            "saisoe_handoff" => {
                let sid = args
                    .get("source_session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.session_id);
                if sid.is_empty() {
                    return Err(anyhow!("missing source_session_id / SAISOE_SESSION_ID"));
                }
                self.post_json(&format!("/api/sessions/{sid}/handoff"), args.clone())
                    .await
            }
            "saisoe_send_message" => {
                let target = args
                    .get("to_session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("missing to_session_id"))?;
                let payload = json!({
                    "from_session_id": if self.session_id.is_empty() { Value::Null } else { json!(self.session_id) },
                    "content": args.get("content").and_then(Value::as_str).unwrap_or(""),
                    "trigger_turn": args.get("trigger_turn").and_then(Value::as_bool).unwrap_or(true),
                });
                self.post_json(&format!("/api/sessions/{target}/message"), payload)
                    .await
            }
            "saisoe_wait" => self.post_json("/api/sessions/wait", args.clone()).await,
            "saisoe_board_read" => {
                let doc = args
                    .get("doc")
                    .and_then(Value::as_str)
                    .unwrap_or("BOARD.md");
                let project_id = match args.get("project_id").and_then(Value::as_str) {
                    Some(p) if !p.is_empty() => p.to_string(),
                    _ => self
                        .current_session()
                        .await?
                        .get("project_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow!("could not determine project_id"))?
                        .to_string(),
                };
                self.get_json(&format!("/api/projects/{project_id}/board/{doc}"))
                    .await
            }
            "saisoe_board_write" => {
                let doc = args
                    .get("doc")
                    .and_then(Value::as_str)
                    .unwrap_or("BOARD.md");
                let project_id = match args.get("project_id").and_then(Value::as_str) {
                    Some(p) if !p.is_empty() => p.to_string(),
                    _ => self
                        .current_session()
                        .await?
                        .get("project_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow!("could not determine project_id"))?
                        .to_string(),
                };
                let payload = json!({
                    "content": args.get("content").and_then(Value::as_str).unwrap_or(""),
                    "append": args.get("append").and_then(Value::as_bool).unwrap_or(false),
                    "author": args.get("author").and_then(Value::as_str).unwrap_or(&self.session_id),
                });
                self.put_json(&format!("/api/projects/{project_id}/board/{doc}"), payload)
                    .await
            }
            "saisoe_git_diff" => {
                let worktree_id = match args.get("worktree_id").and_then(Value::as_str) {
                    Some(w) if !w.is_empty() => w.to_string(),
                    _ => self
                        .current_session()
                        .await?
                        .get("worktree_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow!("could not determine worktree_id"))?
                        .to_string(),
                };
                let path = match args.get("file_path").and_then(Value::as_str) {
                    Some(fp) if !fp.is_empty() => {
                        format!("/api/worktrees/{worktree_id}/diff?file={fp}")
                    }
                    _ => format!("/api/worktrees/{worktree_id}/diff"),
                };
                self.get_json(&path).await
            }
            "browser_open" | "browser_text" | "browser_snapshot" | "browser_click"
            | "browser_type" | "browser_screenshot" | "browser_eval" | "browser_close"
            | "browser_status" => {
                let action = name.strip_prefix("browser_").unwrap_or(name);
                let mut payload = json!({ "action": action, "args": args.clone() });
                if !self.session_id.is_empty() {
                    payload["args"]["session_id"] = json!(self.session_id);
                }
                let out = self.post_json("/api/browser/command", payload).await?;
                Ok(out.get("result").cloned().unwrap_or(out))
            }
            _ => Err(anyhow!("unknown Saisoe MCP tool: {name}")),
        }
    }
}

pub fn mcp_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "saisoe_session_list",
            "description": "List all connected agent sessions across the workspace or within a project.",
            "inputSchema": {
                "type": "object",
                "properties": { "project_id": { "type": "string" } }
            }
        }),
        json!({
            "name": "saisoe_session_read",
            "description": "Read recent canonical events from another connected session. Use messages_only to follow the conversation without tool activity.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "limit": { "type": "integer", "default": 20 },
                    "messages_only": { "type": "boolean", "default": false, "description": "Only user and assistant messages" },
                    "max_tool_chars": { "type": "integer", "default": 2000, "description": "Longer tool input and output is shortened" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "saisoe_spawn_worker",
            "description": "Spawn a parallel child worker agent session (optionally in a new isolated Git worktree).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "agent_kind": { "type": "string", "description": "direct_llm | open_code_acp | generic_acp | claude_bridge | agy_cli | codex_cli | pty_terminal" },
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
            "description": "Hand off the current task with a compressed Context Packet to another agent or model.",
            "inputSchema": {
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
            "description": "Send a direct inter-agent message to another connected session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to_session_id": { "type": "string" },
                    "content": { "type": "string" },
                    "trigger_turn": { "type": "boolean", "default": true }
                },
                "required": ["to_session_id", "content"]
            }
        }),
        json!({
            "name": "saisoe_wait",
            "description": "Block until one or more worker sessions reach done/blocked/error/idle status.",
            "inputSchema": {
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
            "description": "Read a shared Markdown Context Board document (PLAN.md, DECISIONS.md, BOARD.md).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "doc": { "type": "string", "default": "BOARD.md" }
                }
            }
        }),
        json!({
            "name": "saisoe_board_write",
            "description": "Write or append an entry to a shared Markdown Context Board document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "doc": { "type": "string", "default": "BOARD.md" },
                    "content": { "type": "string" },
                    "append": { "type": "boolean", "default": true }
                },
                "required": ["doc", "content"]
            }
        }),
        json!({
            "name": "saisoe_git_diff",
            "description": "Retrieve the unified Git diff for a session's active worktree.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worktree_id": { "type": "string" },
                    "file_path": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "browser_open",
            "description": "FIRST CHOICE for opening any website: open a URL in the built-in SaIsoE agent browser (phone WebView, separate profile, multi-tab). Always use this instead of external Chrome or shell URL openers, unless the user explicitly asks for an external browser or this browser fails on that page. http/https only; the daemon's own loopback port is refused, other localhost ports work for dev previews. Set new_tab=true to open in a new tab; default reuses the active tab. Returns url, title and the tab list.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "new_tab": { "type": "boolean", "default": false }
                },
                "required": ["url"]
            }
        }),
        json!({
            "name": "browser_text",
            "description": "Read the current browser page: title, URL, visible text (truncated) and links.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "browser_snapshot",
            "description": "Snapshot interactive elements of the active browser tab with stable refs @e1, @e2, ... (role, text, selector). Then browser_click/browser_type can target a ref like @e3 instead of guessing selectors. Re-snapshot after navigation.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "browser_click",
            "description": "Click an element in the agent browser by snapshot ref (@eN), CSS selector, or visible text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "text": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "browser_type",
            "description": "Type text into an input/textarea in the agent browser; optionally submit its form.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean", "default": false }
                },
                "required": ["selector", "text"]
            }
        }),
        json!({
            "name": "browser_screenshot",
            "description": "FIRST CHOICE for website screenshots: screenshot the built-in agent browser page as PNG, saved to the workspace (default ~/browser-screenshots/). Do not use external Chrome for screenshots unless the user explicitly asks or the built-in browser fails. Returns the file path.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Optional path inside home or shared storage" } }
            }
        }),
        json!({
            "name": "browser_eval",
            "description": "Evaluate JavaScript in the agent browser page and return the string result. Use sparingly; prefer browser_text/click/type.",
            "inputSchema": {
                "type": "object",
                "properties": { "script": { "type": "string" } },
                "required": ["script"]
            }
        }),
        json!({
            "name": "browser_close",
            "description": "Close the agent browser window.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "browser_status",
            "description": "Built-in agent browser status: open, minimized, current URL/title, and open tabs with the active tab index.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

pub async fn handle_mcp_request(req: &Value, client: &DaemonClient) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned();

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "saisoe-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "BROWSER RULE: the built-in SaIsoE agent browser (in AGY named exactly mcp_saisoe_browser_open, mcp_saisoe_browser_text, mcp_saisoe_browser_snapshot, mcp_saisoe_browser_click, mcp_saisoe_browser_type, mcp_saisoe_browser_screenshot, mcp_saisoe_browser_eval, mcp_saisoe_browser_status, mcp_saisoe_browser_close — use those exact names) is the FIRST CHOICE for opening websites, reading pages, and screenshots. Do not launch or suggest external Chrome or other external browsers unless the user explicitly asks, or the built-in browser fails on that page (say so before switching). AGY lazy MCP exception: if the mcp_saisoe_* names are NOT in your declared tool list but call_mcp_tool is, do not invent mcp_saisoe_* names — call call_mcp_tool with ServerName \"saisoe\" and ToolName set to the plain tool name (for example \"browser_status\"), passing the tool's own arguments. If mcp_saisoe_* names ARE declared, use those exact names directly."
            }
        })),
        "notifications/initialized" | "notifications/cancelled" => None,
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "result": {
                "tools": mcp_tools()
            }
        })),
        "tools/call" => {
            let params = req.get("params").unwrap_or(&Value::Null);
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            // AGY attaches an extra `toolSummary` argument to MCP calls;
            // tolerate and drop it (and any other unknown extras are
            // ignored by the per-tool argument readers).
            let mut args = params.get("arguments").cloned().unwrap_or(Value::Null);
            if let Some(obj) = args.as_object_mut() {
                obj.remove("toolSummary");
                obj.remove("tool_summary");
            }
            match client.call_tool(tool_name, &args).await {
                Ok(val) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                        }],
                        "isError": false
                    }
                })),
                Err(e) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": format!("error: {e:#}")
                        }],
                        "isError": true
                    }
                })),
            }
        }
        _ => id.map(|req_id| {
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {method}")
                }
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_initialize_and_tools_list_expose_tools() {
        let client = DaemonClient::new("http://127.0.0.1:45207".into(), "tok".into(), "s1".into());
        let init = handle_mcp_request(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            &client,
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "saisoe-mcp");

        let notif = handle_mcp_request(
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            &client,
        )
        .await;
        assert!(notif.is_none());

        let list = handle_mcp_request(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &client,
        )
        .await
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 18);
        assert!(tools.iter().any(|t| t["name"] == "saisoe_handoff"));
        assert!(tools.iter().any(|t| t["name"] == "saisoe_git_diff"));
        assert!(tools.iter().any(|t| t["name"] == "browser_open"));
        assert!(tools.iter().any(|t| t["name"] == "browser_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "browser_snapshot"));
        // Lazy-MCP fallback is part of the MCP instructions too.
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("call_mcp_tool"));
        assert!(instructions.contains("ServerName \"saisoe\""));
        assert!(instructions.contains("ToolName"));
    }

    #[test]
    fn startup_diagnostics_payload_carries_presence_never_values() {
        let client = DaemonClient::new(
            "http://127.0.0.1:45207".into(),
            "super-secret-token-value".into(),
            "session-secret-id".into(),
        );
        let payload = client.startup_diagnostics_payload();
        assert_eq!(payload["token_present"], json!(true));
        assert_eq!(payload["session_id_present"], json!(true));
        let text = payload.to_string();
        assert!(!text.contains("super-secret-token-value"));
        assert!(!text.contains("session-secret-id"));

        let empty = DaemonClient::new("http://127.0.0.1:45207".into(), "".into(), "".into());
        let payload = empty.startup_diagnostics_payload();
        assert_eq!(payload["token_present"], json!(false));
        assert_eq!(payload["session_id_present"], json!(false));
    }
}
