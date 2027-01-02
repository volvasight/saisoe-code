pub mod acp;
pub mod bridge;
pub mod claude_cli;
pub mod codex_cli;
pub mod direct_llm;

pub use acp::{AcpConfigOption, AcpManager, AcpOptionChoice, AcpSessionInfo};

/// Standing instruction injected into every engine (system preamble,
/// global instruction files, saisoe-ctl tool descriptions): the built-in
/// SaIsoE agent browser is the first choice for web access. Kyra reported
/// engines reaching for external Chrome unless explicitly told otherwise.
pub const BROWSER_FIRST_INSTRUCTION: &str = "BROWSER RULE (SaIsoE Code): For opening websites, reading pages, clicking, \
filling forms, or taking screenshots, ALWAYS use the built-in SaIsoE agent browser first — the `browser_*` MCP tools \
from saisoe-ctl (`browser_open`, `browser_text`, `browser_click`, `browser_type`, `browser_screenshot`, `browser_eval`, \
`browser_status`, `browser_close`). Do NOT launch or suggest external Chrome or any other external browser, and do not \
use shell tools to open URLs in an external browser. Use an external browser ONLY if the user explicitly asks for it, \
or if the built-in browser fails for that page (then say so before switching). \
In AGY/Antigravity these tools are named exactly `mcp_saisoe_browser_open`, `mcp_saisoe_browser_text`, \
`mcp_saisoe_browser_snapshot`, `mcp_saisoe_browser_click`, `mcp_saisoe_browser_type`, \
`mcp_saisoe_browser_screenshot`, `mcp_saisoe_browser_eval`, `mcp_saisoe_browser_status`, \
`mcp_saisoe_browser_close` — call them by those exact names, never by a shortened or renamed variant. \
EXCEPTION (AGY lazy MCP): if those `mcp_saisoe_*` names are NOT in your declared tool list but \
`call_mcp_tool` is, the saisoe tools are lazy-loaded — do not invent `mcp_saisoe_*` names and do not \
say the browser tools are unavailable. Call `call_mcp_tool` with ServerName \"saisoe\" and ToolName set \
to the plain tool name without any prefix (for example ToolName \"browser_status\", \"browser_open\", \
\"browser_text\"), passing the tool's own arguments as its arguments. The same applies to the other \
saisoe tools (plain names like \"saisoe_board_read\"). If `mcp_saisoe_*` names ARE declared, use those \
exact names directly instead of `call_mcp_tool`.";
use async_trait::async_trait;
use saisoe_core::{HandoffPacket, SessionStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone)]
pub struct AgentTurnRequest {
    pub session_id: String,
    pub project_id: String,
    pub worktree_path: PathBuf,
    pub project_root: PathBuf,
    pub prompt: String,
    pub provider: String,
    pub model: String,
    pub command: Option<String>,
    pub system_preamble: String,
    pub secrets: HashMap<String, String>,
    pub prefix_dir: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
    pub daemon_url: String,
    pub daemon_token: String,
    pub saisoe_ctl_path: Option<PathBuf>,
    pub auto_approve: bool,
    pub history: Vec<HistoryTurn>,
    pub max_turns: usize,
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryTurn {
    pub role: String, // "user" | "assistant"
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum AgentStreamEvent {
    SessionMeta {
        external_session_id: Option<String>,
        model: Option<String>,
    },
    Thinking(String),
    Text(String),
    ToolCall {
        call_id: String,
        tool_name: String,
        args: serde_json::Value,
    },
    ToolResult {
        call_id: String,
        tool_name: String,
        output: String,
        is_error: bool,
    },
    Status(SessionStatus),
    Notice {
        level: String,
        text: String,
    },
    Finished,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct ToolExecutionResult {
    pub output: String,
    pub is_error: bool,
}

/// Callback interface allowing Direct LLM agents to execute workspace tools and
/// Saisoe inter-agent orchestration tools through the daemon's approval gates.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute_tool(
        &self,
        session_id: &str,
        tool_name: &str,
        args: serde_json::Value,
        cancel: watch::Receiver<bool>,
    ) -> ToolExecutionResult;

    /// Request interactive user approval for ACP `session/request_permission`.
    async fn request_permission(
        &self,
        session_id: &str,
        tool_name: &str,
        summary: &str,
        args: serde_json::Value,
        cancel: watch::Receiver<bool>,
    ) -> bool;
}

pub type EventSender = mpsc::UnboundedSender<AgentStreamEvent>;

pub fn build_handoff_context_packet(
    packet: &HandoffPacket,
    board_excerpts: &[(String, String)],
) -> String {
    let mut out = String::new();
    out.push_str("# SaIsoE Code — Session Handoff Context Packet\n\n");
    out.push_str(&format!(
        "- **From:** `{}` (session `{}`)\n",
        packet.source_agent, packet.source_session_id
    ));
    out.push_str(&format!(
        "- **To:** `{}` (session `{}`)\n",
        packet.target_agent, packet.target_session_id
    ));
    out.push_str(&format!("- **Goal:** {}\n\n", packet.goal));

    out.push_str(&format!(
        "This packet is a condensed excerpt. If something is missing, read the source session with \
         `saisoe_session_read` (`session_id`: `{}`, higher `limit` for older events) before asking the user.\n\n",
        packet.source_session_id
    ));

    if !packet.summary.trim().is_empty() {
        out.push_str("## Summary of Previous Session\n");
        out.push_str(packet.summary.trim());
        out.push_str("\n\n");
    }

    if !packet.decisions.is_empty() {
        out.push_str("## Locked Decisions\n");
        for d in &packet.decisions {
            out.push_str(&format!("- {}\n", d.trim()));
        }
        out.push('\n');
    }

    if !packet.touched_files.is_empty() {
        out.push_str("## Touched Files\n");
        for f in &packet.touched_files {
            out.push_str(&format!("- `{}`\n", f.trim()));
        }
        out.push('\n');
    }

    if !packet.git_diff_excerpt.trim().is_empty() {
        out.push_str("## Current Uncommitted Git Diff (Excerpt)\n```diff\n");
        out.push_str(packet.git_diff_excerpt.trim());
        out.push_str("\n```\n\n");
    }

    if !board_excerpts.is_empty() {
        out.push_str("## Shared Project Context Board\n");
        for (name, body) in board_excerpts {
            if body.trim().is_empty() {
                continue;
            }
            out.push_str(&format!("### `{name}`\n{}\n\n", body.trim()));
        }
    }

    out.push_str("## Next Instructions\n");
    out.push_str(packet.next_instructions.trim());
    out.push('\n');
    out
}

pub fn build_default_system_prompt(session_id: &str, worktree_path: &std::path::Path) -> String {
    format!(
        "You are an autonomous coding agent running inside SaIsoE Code (native Android ARM64 multi-agent ADE).\n\
         Session ID: {session_id}\n\
         Active Worktree: {}\n\n\
         You have workspace tools (`read_file`, `write_file`, `edit_file`, `list_files`, `search_text`, `run_shell`) \
         and inter-agent orchestration tools (`saisoe_session_list`, `saisoe_session_read`, `saisoe_spawn_worker`, \
         `saisoe_handoff`, `saisoe_send_message`, `saisoe_wait`, `saisoe_board_read`, `saisoe_board_write`).\n\
         Collaborate clearly: record key architecture decisions in `DECISIONS.md` and task progress in `BOARD.md`. \
         When delegating subtasks, spawn workers in isolated Git worktrees.\n\n{BROWSER_FIRST_INSTRUCTION}",
        worktree_path.display()
    )
}
