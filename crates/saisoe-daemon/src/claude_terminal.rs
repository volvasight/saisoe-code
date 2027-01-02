//! Brings what is said in a session's Claude terminal into the session's own history.
//!
//! Claude writes every conversation to a transcript file. While a terminal is open, new
//! transcript lines are copied into the session, so chat, handoffs and other agents see them.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use saisoe_agents::claude_cli::extract_tool_result_text;
use saisoe_core::CanonicalEventKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::orchestrator::append_and_emit;
use crate::state::AppState;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Claude runs this whenever it starts or switches conversation (`/clear`, `/resume`),
/// which is the only reliable way to know which transcript the terminal is writing to.
const SETTINGS: &str = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"cat >> \"$SAISOE_CLAUDE_STARTS\"; echo >> \"$SAISOE_CLAUDE_STARTS\""}]}]}}"#;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cursor {
    starts_read: usize,
    transcript: Option<PathBuf>,
    offset: u64,
    /// Conversation to continue in chat, until its transcript exists and it has been saved.
    unsaved_sid: Option<String>,
    /// Names of tool calls still waiting for a result, by call id.
    open_calls: HashMap<String, String>,
}

#[derive(Deserialize)]
struct SessionStart {
    session_id: String,
    transcript_path: PathBuf,
    #[serde(default)]
    source: String,
}

fn cursor_key(session_id: &str) -> String {
    format!("claude_terminal:{session_id}")
}

fn starts_path(state: &AppState, session_id: &str) -> PathBuf {
    state
        .data_dir
        .join("claude-terminals")
        .join(format!("{session_id}.jsonl"))
}

/// Call before starting Claude in a terminal. Returns the environment that makes it report
/// its conversations; lines already in the transcript are not imported again.
pub async fn prepare(state: &AppState, session_id: &str) -> Result<Vec<(String, String)>> {
    sync(state, session_id).await?;
    let _guard = state.runs.transcript_lock.lock().await;

    let starts = starts_path(state, session_id);
    let dir = starts.parent().unwrap_or(&state.data_dir);
    tokio::fs::create_dir_all(dir).await?;
    let settings = dir.join("settings.json");
    tokio::fs::write(&settings, SETTINGS).await?;
    tokio::fs::write(&starts, "").await?;

    let resumed = state
        .db
        .get_setting(format!("claude_sid:{session_id}"))
        .await?
        .filter(|sid| !sid.trim().is_empty());
    let transcript = match resumed {
        Some(sid) => find_transcript(&state.prefix_dir, sid.trim()).await,
        None => None,
    };
    let offset = match &transcript {
        Some(path) => file_len(path).await,
        None => 0,
    };
    save(state, session_id, &Cursor { transcript, offset, ..Cursor::default() }).await?;

    Ok(vec![
        ("SAISOE_CLAUDE_SETTINGS".into(), settings.to_string_lossy().into_owned()),
        ("SAISOE_CLAUDE_STARTS".into(), starts.to_string_lossy().into_owned()),
    ])
}

/// Copies new messages into the session until the terminal closes.
pub fn follow(state: AppState, session_id: String, pty_id: String) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            let alive = state.pty.info(&pty_id).is_ok_and(|info| info.alive);
            if let Err(e) = sync(&state, &session_id).await {
                tracing::warn!("could not read the Claude terminal of {session_id}: {e:#}");
            }
            if !alive {
                break;
            }
        }
    });
}

/// Imports what was said in the session's Claude terminal since the last call.
pub async fn sync(state: &AppState, session_id: &str) -> Result<()> {
    let _guard = state.runs.transcript_lock.lock().await;
    let Some(saved) = state
        .db
        .get_setting(cursor_key(session_id))
        .await?
        .filter(|v| !v.is_empty())
    else {
        return Ok(());
    };
    let mut cursor: Cursor = serde_json::from_str(&saved)?;

    let starts = read_starts(&starts_path(state, session_id)).await;
    let mut result = import_lines(state, session_id, &mut cursor).await;
    for start in starts.into_iter().skip(cursor.starts_read) {
        if result.is_err() {
            break;
        }
        cursor.starts_read += 1;
        if cursor.transcript.as_ref() != Some(&start.transcript_path) {
            // Only a new conversation is empty; any other already has lines from before.
            cursor.offset = match start.source.as_str() {
                "startup" | "clear" => 0,
                _ => file_len(&start.transcript_path).await,
            };
            cursor.transcript = Some(start.transcript_path);
            cursor.open_calls.clear();
        }
        cursor.unsaved_sid = Some(start.session_id);
        result = import_lines(state, session_id, &mut cursor).await;
    }

    if let (Some(sid), Some(path)) = (&cursor.unsaved_sid, &cursor.transcript) {
        // Claude creates the transcript with the first message; before that there is
        // nothing chat could resume.
        if path.exists() {
            state
                .db
                .set_setting(format!("claude_sid:{session_id}"), sid.clone())
                .await?;
            cursor.unsaved_sid = None;
        }
    }

    let updated = serde_json::to_string(&cursor)?;
    if updated != saved {
        state.db.set_setting(cursor_key(session_id), updated).await?;
    }
    result
}

/// Forgets a deleted session's terminal.
pub async fn forget(state: &AppState, session_id: &str) {
    let _guard = state.runs.transcript_lock.lock().await;
    let _ = state.db.set_setting(cursor_key(session_id), String::new()).await;
    let _ = tokio::fs::remove_file(starts_path(state, session_id)).await;
}

async fn save(state: &AppState, session_id: &str, cursor: &Cursor) -> Result<()> {
    state
        .db
        .set_setting(cursor_key(session_id), serde_json::to_string(cursor)?)
        .await
}

async fn import_lines(state: &AppState, session_id: &str, cursor: &mut Cursor) -> Result<()> {
    let Some(path) = &cursor.transcript else {
        return Ok(());
    };
    let len = file_len(path).await;
    if len <= cursor.offset {
        return Ok(());
    }
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(SeekFrom::Start(cursor.offset)).await?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await?;

    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            break; // Still being written.
        }
        if let Ok(value) = serde_json::from_slice::<Value>(line) {
            for event in events_from_line(&value, &mut cursor.open_calls) {
                append_and_emit(state, session_id, event).await?;
            }
        }
        cursor.offset += line.len() as u64;
    }
    Ok(())
}

async fn read_starts(path: &Path) -> Vec<SessionStart> {
    let text = tokio::fs::read_to_string(path).await.unwrap_or_default();
    serde_json::Deserializer::from_str(&text)
        .into_iter::<SessionStart>()
        .map_while(|start| start.ok())
        .collect()
}

async fn file_len(path: &Path) -> u64 {
    tokio::fs::metadata(path).await.map_or(0, |m| m.len())
}

async fn find_transcript(prefix_dir: &Path, claude_sid: &str) -> Option<PathBuf> {
    let file_name = format!("{claude_sid}.jsonl");
    let mut projects = tokio::fs::read_dir(prefix_dir.join("home/.claude/projects")).await.ok()?;
    while let Ok(Some(project)) = projects.next_entry().await {
        let path = project.path().join(&file_name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// What a transcript line adds to the session. Lines written by chat turns are skipped
/// because chat records those itself.
fn events_from_line(
    line: &Value,
    open_calls: &mut HashMap<String, String>,
) -> Vec<CanonicalEventKind> {
    let flag = |name: &str| line.get(name).and_then(Value::as_bool).unwrap_or(false);
    let text_of = |value: &Value, name: &str| {
        value.get(name).and_then(Value::as_str).unwrap_or_default().to_string()
    };
    if text_of(line, "entrypoint") != "cli"
        || flag("isSidechain")
        || flag("isMeta")
        || flag("isCompactSummary")
        || text_of(line, "promptSource") == "system"
    {
        return Vec::new();
    }

    let line_type = text_of(line, "type");
    if line_type == "attachment" {
        // Typed while Claude was still working.
        let attachment = &line["attachment"];
        let is_prompt = attachment["type"] == "queued_command"
            && attachment["commandMode"] == "prompt"
            && attachment["origin"]["kind"].as_str().unwrap_or("human") == "human";
        return if is_prompt {
            user_text(&attachment["prompt"]).into_iter().collect()
        } else {
            Vec::new()
        };
    }

    let content = &line["message"]["content"];
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    match line_type.as_str() {
        "user" => {
            let mut events: Vec<_> = blocks
                .iter()
                .filter(|block| block["type"] == "tool_result")
                .map(|block| {
                    let call_id = text_of(block, "tool_use_id");
                    CanonicalEventKind::ToolResult {
                        tool_name: open_calls.remove(&call_id).unwrap_or_else(|| "tool".into()),
                        output: extract_tool_result_text(block.get("content")),
                        is_error: block["is_error"].as_bool().unwrap_or(false),
                        call_id,
                    }
                })
                .collect();
            events.extend(user_text(content));
            events
        }
        "assistant" => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some(CanonicalEventKind::AssistantMessage {
                    text: text_of(block, "text"),
                    // Terminal transcript: no proxy attribution for this line.
                    route: None,
                }),
                "thinking" => Some(CanonicalEventKind::Thinking {
                    text: text_of(block, "thinking"),
                }),
                "tool_use" => {
                    let (call_id, tool_name) = (text_of(block, "id"), text_of(block, "name"));
                    open_calls.insert(call_id.clone(), tool_name.clone());
                    Some(CanonicalEventKind::ToolCall {
                        call_id,
                        tool_name,
                        args: block["input"].clone(),
                    })
                }
                _ => None,
            })
            .filter(|event| {
                !matches!(event, CanonicalEventKind::AssistantMessage { text, .. }
                    | CanonicalEventKind::Thinking { text } if text.trim().is_empty())
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The message a person typed, from either form Claude stores it in.
fn user_text(content: &Value) -> Option<CanonicalEventKind> {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => block["text"].as_str(),
                "image" => Some("[Image]"),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    if text.starts_with("[Request interrupted by user") {
        return Some(CanonicalEventKind::SystemNotice {
            level: "info".into(),
            text: "Interrupted in the terminal.".into(),
        });
    }
    let text = if text.starts_with("<command-") {
        let command = tag_text(text, "command-name")?;
        let args = tag_text(text, "command-args").unwrap_or_default();
        format!("{command} {args}").trim().to_string()
    } else if ["<local-command-", "<bash-", "<task-notification>"]
        .iter()
        .any(|tag| text.starts_with(tag))
    {
        return None;
    } else {
        text.to_string()
    };
    (!text.is_empty()).then_some(CanonicalEventKind::UserMessage { text })
}

fn tag_text<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{tag}>"))?;
    let (inner, _) = rest.split_once(&format!("</{tag}>"))?;
    Some(inner.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn import(lines: &[Value]) -> Vec<Value> {
        let mut open_calls = HashMap::new();
        lines
            .iter()
            .flat_map(|line| events_from_line(line, &mut open_calls))
            .map(|event| serde_json::to_value(event).unwrap())
            .collect()
    }

    fn user(content: Value) -> Value {
        json!({ "type": "user", "entrypoint": "cli", "message": { "content": content } })
    }

    #[test]
    fn reads_a_terminal_conversation() {
        let events = import(&[
            user(json!("Run it")),
            json!({ "type": "assistant", "entrypoint": "cli", "message": { "content": [
                { "type": "thinking", "thinking": "" },
                { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } },
            ] } }),
            user(json!([{ "type": "tool_result", "tool_use_id": "t1", "content": "a.go" }])),
            json!({ "type": "attachment", "entrypoint": "cli", "attachment": {
                "type": "queued_command", "commandMode": "prompt", "prompt": "And test it",
                "origin": { "kind": "human" },
            } }),
            json!({ "type": "assistant", "entrypoint": "cli", "message": { "content": [
                { "type": "text", "text": "Done" },
            ] } }),
            user(json!([{ "type": "text", "text": "[Request interrupted by user]" }])),
            user(json!("<command-name>/review</command-name>\n<command-args>main.go</command-args>")),
        ]);
        assert_eq!(
            events,
            [
                json!({ "type": "user_message", "text": "Run it" }),
                json!({ "type": "tool_call", "call_id": "t1", "tool_name": "Bash", "args": { "command": "ls" } }),
                json!({ "type": "tool_result", "call_id": "t1", "tool_name": "Bash", "output": "a.go", "is_error": false }),
                json!({ "type": "user_message", "text": "And test it" }),
                json!({ "type": "assistant_message", "text": "Done" }),
                json!({ "type": "system_notice", "level": "info", "text": "Interrupted in the terminal." }),
                json!({ "type": "user_message", "text": "/review main.go" }),
            ]
        );
    }

    #[test]
    fn skips_chat_turns_and_what_nobody_typed() {
        let with = |key: &str, value: Value| {
            let mut line = user(json!("hidden"));
            line[key] = value;
            line
        };
        let events = import(&[
            with("entrypoint", json!("sdk-cli")),
            with("isMeta", json!(true)),
            with("isSidechain", json!(true)),
            with("isCompactSummary", json!(true)),
            with("promptSource", json!("system")),
            user(json!("<local-command-stdout>ok</local-command-stdout>")),
            json!({ "type": "attachment", "entrypoint": "cli", "attachment": {
                "type": "queued_command", "commandMode": "task-notification", "prompt": "hidden",
            } }),
        ]);
        assert!(events.is_empty(), "{events:?}");
    }
}
