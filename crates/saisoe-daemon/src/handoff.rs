//! Builds the context a handoff carries over from the source session's history.

use saisoe_core::{CanonicalEvent, CanonicalEventKind, Session};
use serde_json::Value;
use std::path::Path;
use std::time::SystemTime;

const PACKET_HEADING: &str = "# SaIsoE Code — Session Handoff Context Packet";
const ORIGINAL_REQUEST: &str = "**Original request:** ";

/// Shortens `text` to at most `max_bytes` without splitting a character.
pub fn truncate_text(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("\n... [truncated]");
}

/// Shortens every string inside a JSON value.
pub fn shorten_strings(value: &mut Value, max_bytes: usize) {
    match value {
        Value::String(text) => truncate_text(text, max_bytes),
        Value::Array(items) => items.iter_mut().for_each(|v| shorten_strings(v, max_bytes)),
        Value::Object(map) => map.values_mut().for_each(|v| shorten_strings(v, max_bytes)),
        _ => {}
    }
}

fn one_line(text: &str, max_chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn user_messages(events: &[CanonicalEvent]) -> impl DoubleEndedIterator<Item = &str> {
    events.iter().filter_map(|ev| match &ev.payload {
        CanonicalEventKind::UserMessage { text } if !text.trim().is_empty() => Some(text.trim()),
        _ => None,
    })
}

/// The request that started the work. When the session itself began with a handoff,
/// this is the request carried by that packet, so it survives a chain of handoffs.
pub fn original_request(opening: &[CanonicalEvent]) -> Option<String> {
    let first = user_messages(opening).next()?;
    if !first.starts_with(PACKET_HEADING) {
        return Some(one_line(first, 600));
    }
    first
        .lines()
        .find_map(|line| line.strip_prefix(ORIGINAL_REQUEST))
        .or_else(|| {
            first
                .lines()
                .find_map(|line| line.strip_prefix("- **Goal:** "))
        })
        .map(|request| one_line(request, 600))
}

/// Length of what the user wrote, leaving out the paths of attached images.
fn written_length(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("[Attached image: "))
        .map(|line| line.chars().count())
        .sum()
}

/// Too short to say what the work is about, such as "continue" or "read this session".
pub fn is_brief(text: &str) -> bool {
    written_length(text) < 20
}

/// Condenses the session into the original request, the most detailed requests, the
/// latest user messages and the agent's last reply.
pub fn digest_session(
    original_request: Option<&str>,
    messages: &[CanonicalEvent],
    recent: &[CanonicalEvent],
) -> String {
    let mut out = String::new();
    if let Some(request) = original_request {
        out.push_str(&format!("{ORIGINAL_REQUEST}{request}\n"));
    }

    let mut earlier: Vec<&str> = user_messages(messages)
        .filter(|text| !text.starts_with(PACKET_HEADING))
        .collect();
    let latest = earlier.split_off(earlier.len().saturating_sub(6));

    let mut detailed: Vec<(usize, &str)> = earlier
        .into_iter()
        .enumerate()
        .filter(|(_, text)| !is_brief(text) && original_request != Some(&one_line(text, 600)))
        .collect();
    detailed.sort_by_key(|(_, text)| std::cmp::Reverse(written_length(text)));
    detailed.truncate(5);
    detailed.sort_by_key(|(position, _)| *position);
    if !detailed.is_empty() {
        out.push_str("\n**Main requests along the way (oldest first):**\n");
        for (_, text) in detailed {
            out.push_str(&format!("- {}\n", one_line(text, 300)));
        }
    }

    if !latest.is_empty() {
        out.push_str("\n**Latest user messages (oldest first):**\n");
        for text in latest {
            out.push_str(&format!("- {}\n", one_line(text, 300)));
        }
    }

    let last_reply = recent.iter().rev().find_map(|ev| match &ev.payload {
        CanonicalEventKind::AssistantMessage { text, .. } if !text.trim().is_empty() => {
            Some(text.trim().to_string())
        }
        _ => None,
    });
    if let Some(mut reply) = last_reply {
        truncate_text(&mut reply, 2000);
        out.push_str("\n**Last reply from the previous agent:**\n");
        for line in reply.lines() {
            out.push_str(&format!("> {line}\n"));
        }
    }
    out.trim().to_string()
}

/// Text placed before a message that brings along another session's context.
pub fn context_packet(source: &Session, digest: &str, files: &[String]) -> String {
    let mut out = format!(
        "# SaIsoE Code — Context From Another Session\n\n\
         The user continues work from session “{}” (`{}`). This is a condensed excerpt. If \
         something is missing, read that session with `saisoe_session_read` (higher `limit` for \
         older events) before asking the user.\n\n{digest}\n\n",
        source.title, source.id
    );
    if !files.is_empty() {
        out.push_str("## Touched Files\n");
        for file in files {
            out.push_str(&format!("- `{file}`\n"));
        }
        out.push('\n');
    }
    out.push_str("## Message\n");
    out
}

/// Files written by tool calls. Every engine names its tools differently, so a call
/// counts as a write when its arguments carry both a path and new content.
pub fn written_files(events: &[CanonicalEvent], worktree: &str) -> Vec<String> {
    const PATH_KEYS: [&str; 4] = ["file_path", "filePath", "notebook_path", "path"];
    const CONTENT_KEYS: [&str; 8] = [
        "content",
        "new_string",
        "newString",
        "new_text",
        "newText",
        "new_source",
        "edits",
        "diff",
    ];
    let root = format!("{}/", worktree.trim_end_matches('/'));
    let mut files: Vec<String> = Vec::new();
    for ev in events {
        let CanonicalEventKind::ToolCall { tool_name, args, .. } = &ev.payload else {
            continue;
        };
        let writes = matches!(tool_name.as_str(), "write_file" | "edit_file")
            || CONTENT_KEYS.iter().any(|key| args.get(key).is_some());
        let path = PATH_KEYS
            .iter()
            .find_map(|key| args.get(key).and_then(Value::as_str));
        if let (true, Some(path)) = (writes, path) {
            let path = path.strip_prefix(&root).unwrap_or(path).to_string();
            if !files.contains(&path) {
                files.push(path);
            }
        }
    }
    files
}

/// Files changed since `since`, newest first. Used where there is no Git status to ask,
/// because agents also change files through shell commands.
pub fn files_modified_since(root: &Path, since: SystemTime, limit: usize) -> Vec<String> {
    const SKIPPED_DIRS: [&str; 8] = [
        "node_modules",
        "vendor",
        "target",
        "dist",
        "build",
        "storage",
        "venv",
        "__pycache__",
    ];
    let mut entries_left = 20_000;
    let mut dirs = vec![root.to_path_buf()];
    let mut found: Vec<(SystemTime, String)> = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if entries_left == 0 {
                break;
            }
            entries_left -= 1;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref()) {
                    dirs.push(entry.path());
                }
            } else if meta.is_file() && !name.ends_with(".log") {
                let path = entry.path();
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                if let (true, Ok(path)) = (modified >= since, path.strip_prefix(root)) {
                    found.push((modified, path.to_string_lossy().into_owned()));
                }
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().take(limit).map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    fn events(payloads: Vec<CanonicalEventKind>) -> Vec<CanonicalEvent> {
        payloads
            .into_iter()
            .enumerate()
            .map(|(i, payload)| CanonicalEvent {
                id: format!("e{i}"),
                session_id: "s".into(),
                seq: i as i64 + 1,
                payload,
                created_at: Utc::now(),
            })
            .collect()
    }
    fn user(text: &str) -> CanonicalEventKind {
        CanonicalEventKind::UserMessage { text: text.into() }
    }
    fn agent(text: &str) -> CanonicalEventKind {
        CanonicalEventKind::AssistantMessage { text: text.into(), route: None }
    }
    fn tool(name: &str, args: Value) -> CanonicalEventKind {
        CanonicalEventKind::ToolCall {
            call_id: "c".into(),
            tool_name: name.into(),
            args,
        }
    }

    #[test]
    fn truncates_between_characters() {
        let mut text = "ab—cd".to_string();
        truncate_text(&mut text, 3);
        assert_eq!(text, "ab\n... [truncated]");

        let mut short = "—".to_string();
        truncate_text(&mut short, 3);
        assert_eq!(short, "—");
    }

    #[test]
    fn digest_covers_the_request_latest_messages_and_last_reply() {
        let evs = events(vec![
            user("Buat aplikasi\ncatatan keuangan"),
            agent("Rancangan awal"),
            user("Gas"),
            agent("Backend selesai.\nTinggal halaman laporan."),
        ]);
        let request = original_request(&evs);
        assert_eq!(request.as_deref(), Some("Buat aplikasi catatan keuangan"));
        let digest = digest_session(request.as_deref(), &evs, &evs);
        assert!(digest.contains("**Original request:** Buat aplikasi catatan keuangan"));
        assert!(digest.contains("- Gas"));
        assert!(digest.contains("> Backend selesai.\n> Tinggal halaman laporan."));
        assert!(!digest.contains("Rancangan awal"));
        assert_eq!(digest_session(None, &[], &[]), "");
    }

    #[test]
    fn digest_keeps_detailed_requests_from_a_long_session() {
        let mut messages = vec![
            user("Baca sesi ini"),
            user("Buat aplikasi catatan keuangan dengan Laravel Go"),
            user("Lanjutkan pengembangan di repo saisoe-code sambil jalan"),
        ];
        messages.extend((0..6).map(|_| user("Gas")));
        let evs = events(messages);
        let request = original_request(&evs);
        assert!(is_brief(request.as_deref().unwrap()));
        let digest = digest_session(request.as_deref(), &evs, &evs);
        let app = digest.find("- Buat aplikasi catatan keuangan").unwrap();
        let repo = digest.find("- Lanjutkan pengembangan di repo").unwrap();
        assert!(app < repo);
        assert_eq!(digest.matches("- Gas").count(), 6);
        assert_eq!(digest.matches("Baca sesi ini").count(), 1);
    }

    #[test]
    fn brief_messages_are_not_a_goal() {
        assert!(is_brief(" Lanjutkan "));
        assert!(is_brief("Baca sesi ini"));
        assert!(is_brief("[Attached image: /data/user/0/attachments/2c557790.jpg]\nIni"));
        assert!(!is_brief("Implement auth skeleton"));
    }

    #[test]
    fn finds_files_changed_by_any_means() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in ["old.go", "new.go", "src/app.go", "node_modules/x.js", ".cache/y", "dev.log"] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let started = SystemTime::now() - std::time::Duration::from_secs(60);
        let set_age = |path: &str, secs| {
            let file = std::fs::File::options().write(true).open(root.join(path)).unwrap();
            file.set_modified(SystemTime::now() - std::time::Duration::from_secs(secs)).unwrap();
        };
        set_age("old.go", 3600);
        set_age("new.go", 30);
        assert_eq!(files_modified_since(root, started, 10), ["src/app.go", "new.go"]);
        assert_eq!(files_modified_since(root, started, 1), ["src/app.go"]);
    }

    #[test]
    fn original_request_survives_a_chain_of_handoffs() {
        let packet = format!(
            "{PACKET_HEADING}\n\n- **Goal:** Lanjutkan\n\n{ORIGINAL_REQUEST}Buat aplikasi keuangan\n"
        );
        let evs = events(vec![user(&packet), user("Perbaiki grafik")]);
        assert_eq!(original_request(&evs).as_deref(), Some("Buat aplikasi keuangan"));
        let digest = digest_session(None, &evs, &evs);
        assert!(digest.contains("- Perbaiki grafik"));
        assert!(!digest.contains("Context Packet"));

        let old_packet = format!("{PACKET_HEADING}\n\n- **Goal:** Review auth\n");
        assert_eq!(
            original_request(&events(vec![user(&old_packet)])).as_deref(),
            Some("Review auth")
        );
    }

    #[test]
    fn finds_written_files_from_every_engine() {
        let evs = events(vec![
            tool("Read", json!({ "file_path": "/repo/README.md" })),
            tool("Write", json!({ "file_path": "/repo/a.go", "content": "x" })),
            tool("Edit", json!({ "file_path": "/repo/a.go", "new_string": "y" })),
            tool("edit", json!({ "filePath": "/repo/b.go", "newString": "z" })),
            tool("write_file", json!({ "path": "c.go" })),
            tool("Write", json!({ "file_path": "/elsewhere/d.go", "content": "" })),
        ]);
        assert_eq!(
            written_files(&evs, "/repo"),
            ["a.go", "b.go", "c.go", "/elsewhere/d.go"]
        );
    }
}
