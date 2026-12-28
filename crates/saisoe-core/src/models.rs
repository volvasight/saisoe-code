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
    KiloCli,
    QwenCli,
    KimiCli,
    MiniMaxCli,
    DeepSeekCli,
    OpenClawCli,
    HermesCli,
    ZCodeCli,
    MuseCodeCli,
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
            AgentKind::KiloCli => "kilo_cli",
            AgentKind::QwenCli => "qwen_cli",
            AgentKind::KimiCli => "kimi_cli",
            AgentKind::MiniMaxCli => "minimax_cli",
            AgentKind::DeepSeekCli => "deepseek_cli",
            AgentKind::OpenClawCli => "openclaw_cli",
            AgentKind::HermesCli => "hermes_cli",
            AgentKind::ZCodeCli => "zcode_cli",
            AgentKind::MuseCodeCli => "muse_code_cli",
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
            "kilo_cli" | "kilo" | "kilocode" => AgentKind::KiloCli,
            "qwen_cli" | "qwen" | "qwen_code" => AgentKind::QwenCli,
            "kimi_cli" | "kimi" | "kimi_code" => AgentKind::KimiCli,
            "minimax_cli" | "minimax" | "mcode" | "minimax_code" => AgentKind::MiniMaxCli,
            "deepseek_cli" | "deepseek" | "dsh" | "deepseek_harness" => AgentKind::DeepSeekCli,
            "openclaw_cli" | "openclaw" => AgentKind::OpenClawCli,
            "hermes_cli" | "hermes" | "hermes_agent" => AgentKind::HermesCli,
            "zcode_cli" | "zcode" => AgentKind::ZCodeCli,
            "muse_code_cli" | "muse" | "muse_code" => AgentKind::MuseCodeCli,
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
            AgentKind::KiloCli => "Kilo Code",
            AgentKind::QwenCli => "Qwen Code",
            AgentKind::KimiCli => "Kimi Code",
            AgentKind::MiniMaxCli => "MiniMax Code",
            AgentKind::DeepSeekCli => "DeepSeek Harness",
            AgentKind::OpenClawCli => "OpenClaw",
            AgentKind::HermesCli => "Hermes Agent",
            AgentKind::ZCodeCli => "ZCode",
            AgentKind::MuseCodeCli => "Muse Code",
        }
    }

    pub fn is_acp(&self) -> bool {
        matches!(
            self,
            AgentKind::OpenCodeAcp
                | AgentKind::GenericAcp
                | AgentKind::AgyCli
                | AgentKind::KiloCli
                | AgentKind::QwenCli
                | AgentKind::KimiCli
                | AgentKind::MiniMaxCli
                | AgentKind::DeepSeekCli
                | AgentKind::OpenClawCli
                | AgentKind::HermesCli
        )
    }

    pub fn session_id_setting_prefix(&self) -> Option<&'static str> {
        match self {
            AgentKind::OpenCodeAcp | AgentKind::GenericAcp => Some("opencode_sid"),
            AgentKind::AgyCli => Some("agy_sid"),
            AgentKind::CodexCli => Some("codex_sid"),
            AgentKind::ClaudeBridge => Some("claude_sid"),
            AgentKind::KiloCli => Some("kilo_sid"),
            AgentKind::QwenCli => Some("qwen_sid"),
            AgentKind::KimiCli => Some("kimi_sid"),
            AgentKind::MiniMaxCli => Some("minimax_sid"),
            AgentKind::DeepSeekCli => Some("deepseek_sid"),
            AgentKind::OpenClawCli => Some("openclaw_sid"),
            AgentKind::HermesCli => Some("hermes_sid"),
            AgentKind::ZCodeCli => Some("zcode_sid"),
            AgentKind::MuseCodeCli => Some("muse_sid"),
            AgentKind::DirectLlm | AgentKind::PtyTerminal => None,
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
            AgentKind::KiloCli => "kilo",
            AgentKind::QwenCli => "qwen",
            AgentKind::KimiCli => "kimi",
            AgentKind::MiniMaxCli => "minimax",
            AgentKind::DeepSeekCli => "deepseek",
            AgentKind::OpenClawCli => "openclaw",
            AgentKind::HermesCli => "hermes",
            AgentKind::ZCodeCli => "zcode",
            AgentKind::MuseCodeCli => "muse",
        }
    }

    pub fn default_command(&self) -> Option<&'static str> {
        match self {
            AgentKind::OpenCodeAcp => Some("opencode acp"),
            AgentKind::GenericAcp | AgentKind::DirectLlm | AgentKind::PtyTerminal => None,
            AgentKind::ClaudeBridge => Some("native_glibc"),
            AgentKind::AgyCli => Some("agy acp"),
            AgentKind::CodexCli => Some("codex"),
            AgentKind::KiloCli => Some("kilo acp"),
            AgentKind::QwenCli => Some("qwen --acp"),
            AgentKind::KimiCli => Some("kimi acp"),
            AgentKind::MiniMaxCli => Some("mcode acp"),
            AgentKind::DeepSeekCli => Some("dsh --profile acp"),
            AgentKind::OpenClawCli => Some("openclaw acp"),
            AgentKind::HermesCli => Some("hermes acp"),
            AgentKind::ZCodeCli => Some("zcode"),
            AgentKind::MuseCodeCli => Some("muse"),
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
