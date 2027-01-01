use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    OpenCodeAcp,
    GenericAcp,
    DirectLlm,
    PtyTerminal,
    ClaudeBridge,
    AgyCli,
    CodexCli,
    HermesCli,
    /// Tombstone for sessions created by removed engines (v1.4.12:
    /// Kilo, Qwen, Kimi, MiniMax, DeepSeek, OpenClaw, ZCode; v1.4.21:
    /// Muse Code, whose static binary is killed by Android seccomp).
    /// Old sessions stay readable; they can no longer run.
    RemovedCli,
}

impl AgentKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentKind::OpenCodeAcp => "open_code_acp",
            AgentKind::GenericAcp => "generic_acp",
            AgentKind::DirectLlm => "direct_llm",
            AgentKind::PtyTerminal => "pty_terminal",
            AgentKind::ClaudeBridge => "claude_bridge",
            AgentKind::AgyCli => "agy_cli",
            AgentKind::CodexCli => "codex_cli",
            AgentKind::HermesCli => "hermes_cli",
            AgentKind::RemovedCli => "removed_cli",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "open_code_acp" | "opencode_acp" | "opencode" => AgentKind::OpenCodeAcp,
            "generic_acp" | "acp" => AgentKind::GenericAcp,
            "direct_llm" | "direct" | "llm" => AgentKind::DirectLlm,
            "pty_terminal" | "pty" | "terminal" => AgentKind::PtyTerminal,
            "claude_bridge" | "claude" | "bridge" => AgentKind::ClaudeBridge,
            "agy_cli" | "agy" | "antigravity" | "antigravity_cli" => AgentKind::AgyCli,
            "codex_cli" | "codex" | "openai_codex" => AgentKind::CodexCli,
            "kilo_cli" | "kilo" | "kilocode" => AgentKind::RemovedCli,
            "qwen_cli" | "qwen" | "qwen_code" => AgentKind::RemovedCli,
            "kimi_cli" | "kimi" | "kimi_code" => AgentKind::RemovedCli,
            "minimax_cli" | "minimax" | "mcode" | "minimax_code" => AgentKind::RemovedCli,
            "deepseek_cli" | "deepseek" | "dsh" | "deepseek_harness" => AgentKind::RemovedCli,
            "openclaw_cli" | "openclaw" => AgentKind::RemovedCli,
            "hermes_cli" | "hermes" | "hermes_agent" => AgentKind::HermesCli,
            "zcode_cli" | "zcode" => AgentKind::RemovedCli,
            "muse_code_cli" | "muse" | "muse_code" => AgentKind::RemovedCli,
            "removed_cli" => AgentKind::RemovedCli,
            _ => AgentKind::DirectLlm,
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            AgentKind::OpenCodeAcp => "OpenCode ACP",
            AgentKind::GenericAcp => "ACP Agent",
            AgentKind::DirectLlm => "Direct BYOK LLM",
            AgentKind::PtyTerminal => "Terminal PTY",
            AgentKind::ClaudeBridge => "Claude Code",
            AgentKind::AgyCli => "AGY CLI",
            AgentKind::CodexCli => "Codex CLI",
            AgentKind::HermesCli => "Hermes Agent",
            AgentKind::RemovedCli => "Engine removed",
        }
    }

    /// True for the tombstone kind old sessions of removed engines parse to.
    pub fn is_removed(&self) -> bool {
        matches!(self, AgentKind::RemovedCli)
    }

    pub fn is_acp(&self) -> bool {
        matches!(
            self,
            AgentKind::OpenCodeAcp
                | AgentKind::GenericAcp
                | AgentKind::AgyCli
                | AgentKind::HermesCli
        )
    }

    pub fn session_id_setting_prefix(&self) -> Option<&'static str> {
        match self {
            AgentKind::OpenCodeAcp | AgentKind::GenericAcp => Some("opencode_sid"),
            AgentKind::AgyCli => Some("agy_sid"),
            AgentKind::CodexCli => Some("codex_sid"),
            AgentKind::ClaudeBridge => Some("claude_sid"),
            AgentKind::HermesCli => Some("hermes_sid"),
            AgentKind::DirectLlm | AgentKind::PtyTerminal | AgentKind::RemovedCli => None,
        }
    }

    pub fn default_provider(&self) -> &'static str {
        match self {
            AgentKind::OpenCodeAcp => "opencode",
            AgentKind::GenericAcp => "acp",
            AgentKind::DirectLlm => "anthropic",
            AgentKind::PtyTerminal => "shell",
            AgentKind::ClaudeBridge => "claude-bridge",
            AgentKind::AgyCli => "agy",
            AgentKind::CodexCli => "codex",
            AgentKind::HermesCli => "hermes",
            AgentKind::RemovedCli => "removed",
        }
    }

    pub fn default_command(&self) -> Option<&'static str> {
        match self {
            AgentKind::OpenCodeAcp => Some("opencode acp"),
            AgentKind::GenericAcp | AgentKind::DirectLlm | AgentKind::PtyTerminal | AgentKind::RemovedCli => None,
            AgentKind::ClaudeBridge => Some("native_glibc"),
            AgentKind::AgyCli => Some("agy acp"),
            AgentKind::CodexCli => Some("codex"),
            AgentKind::HermesCli => Some("hermes-acp"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionStatus::Idle => "idle",
            SessionStatus::Working => "working",
            SessionStatus::Blocked => "blocked",
            SessionStatus::Done => "done",
            SessionStatus::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "idle" => SessionStatus::Idle,
            "working" => SessionStatus::Working,
            "blocked" => SessionStatus::Blocked,
            "done" => SessionStatus::Done,
            "error" => SessionStatus::Error,
            _ => SessionStatus::Idle,
        }
    }

    pub fn is_terminal_state(&self) -> bool {
        matches!(
            self,
            SessionStatus::Done | SessionStatus::Blocked | SessionStatus::Error | SessionStatus::Idle
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub is_git: bool,
    pub default_branch: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Worktree {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub path: String,
    pub branch: String,
    pub is_main: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub worktree_id: String,
    pub parent_session_id: Option<String>,
    pub handoff_from_session_id: Option<String>,
    pub title: String,
    pub agent_kind: AgentKind,
    pub provider: String,
    pub model: String,
    pub command: Option<String>,
    pub status: SessionStatus,
    pub unread: bool,
    pub auto_approve: bool,
    pub pty_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CanonicalEventKind {
    UserMessage {
        text: String,
    },
    AssistantMessage {
        text: String,
    },
    Thinking {
        text: String,
    },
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
    ApprovalRequest {
        approval_id: String,
        tool_name: String,
        summary: String,
        args: serde_json::Value,
    },
    ApprovalDecision {
        approval_id: String,
        approved: bool,
        reason: Option<String>,
    },
    HandoffNotice {
        handoff_id: String,
        direction: String, // "outgoing" | "incoming"
        peer_session_id: String,
        peer_agent: String,
        summary: String,
    },
    AgentMessage {
        from_session_id: String,
        to_session_id: String,
        text: String,
    },
    SystemNotice {
        level: String, // "info" | "warn" | "error"
        text: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalEvent {
    pub id: String,
    pub session_id: String,
    pub seq: i64,
    pub payload: CanonicalEventKind,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalItem {
    pub id: String,
    pub session_id: String,
    pub tool_name: String,
    pub summary: String,
    pub args: serde_json::Value,
    pub status: String, // "pending" | "approved" | "rejected"
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffPacket {
    pub id: String,
    pub source_session_id: String,
    pub target_session_id: String,
    pub source_agent: String,
    pub target_agent: String,
    pub goal: String,
    pub summary: String,
    pub decisions: Vec<String>,
    pub touched_files: Vec<String>,
    pub git_diff_excerpt: String,
    pub next_instructions: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterAgentMessage {
    pub id: String,
    pub from_session_id: String,
    pub to_session_id: String,
    pub content: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeKind {
    NativeGlibcClaude,
    SshHost,
    CustomLocalCommand,
}

impl BridgeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            BridgeKind::NativeGlibcClaude => "native_glibc_claude",
            BridgeKind::SshHost => "ssh_host",
            BridgeKind::CustomLocalCommand => "custom_local_command",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "native_glibc_claude" | "local_proot_claude" | "termux_proot_claude" => {
                BridgeKind::NativeGlibcClaude
            }
            "ssh_host" => BridgeKind::SshHost,
            _ => BridgeKind::CustomLocalCommand,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeConfig {
    pub id: String,
    pub name: String,
    pub kind: BridgeKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub distro: String,
    pub remote_workdir: String,
    pub command: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitFileStatus {
    pub path: String,
    pub status: String,
    pub staged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardDoc {
    pub name: String,
    pub content: String,
    pub updated_at: DateTime<Utc>,
}
