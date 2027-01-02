//! AGY browser diagnostics (tahap 5): a small, bounded, rotating log
//! Kyra can read on the phone (Settings -> System -> Diagnostics)
//! when AGY does not call the saisoe browser tools.
//!
//! What is recorded, and nothing else:
//! - Gemini requests that pass through the daemon proxy (9router /
//!   offline routes): the tool names AGY declared in
//!   `functionDeclarations`, whether any `mcp_saisoe_*` name was
//!   among them, whether the lazy `call_mcp_tool` was declared, and
//!   which instruction mode the proxy applied (eager exact names vs
//!   lazy `call_mcp_tool`).
//! - Gemini responses on those routes: HTTP status and whether a
//!   `functionCall` came back (plus the called tool names only).
//! - `saisoe-ctl mcp` startups: whether `SAISOE_TOKEN` was present
//!   or empty in its environment (never the value), likewise
//!   session-id / daemon-url presence, and the engine label if the
//!   spawning engine passed one through.
//!
//! Never recorded: chat content, prompts, tool arguments/results,
//! tokens, API keys, session ids, URLs. Tool names are sanitised
//! and truncated, the entry count is capped, and the on-disk
//! JSON-lines file rotates (rewritten from the ring) past a byte
//! cap, so the log cannot grow without bound.
//!
//! Note the blind spot, by construction: AGY on its built-in login
//! (tahap 4) does not pass through the daemon proxy, so no
//! `gemini_request`/`gemini_response` entries appear for it — only
//! the `saisoe_ctl_start` entries, which do not depend on the
//! model route. The UI says so instead of implying coverage.

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Ring capacity: entries kept in memory and in the rotated file.
pub const MAX_ENTRIES: usize = 200;
/// On-disk cap; past this the file is rewritten from the ring.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_TOOL_NAMES: usize = 128;
const MAX_TOOL_NAME_CHARS: usize = 96;
/// Unverified saisoe-ctl reports (token empty/invalid, so the
/// report itself cannot be authenticated) are throttled so a local
/// process cannot flood the ring and push real entries out.
const UNVERIFIED_CTL_MIN_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgyDiagEntry {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    /// `gemini_request` | `gemini_response` | `saisoe_ctl_start`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// `eager_exact` | `lazy_call_mcp_tool` | `none_declared`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saisoe_eager_declared: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_mcp_tool_declared: Option<bool>,
    /// Per-functionResponse summary in a request history:
    /// `name:ok:id_match` / `name:error:<kind>:id_mismatch` /
    /// `name:ok:id_missing`. Status and id pairing only, never
    /// the tool result content.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub function_responses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// `None` = unknown (error body streamed through unread, or the
    /// upstream could not be reached at all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_function_call: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub function_call_names: Vec<String>,
    /// `call_mcp_tool` dispatches seen in the reply, as
    /// `ServerName/ToolName` only — never the Arguments content.
    /// Phone log v1.4.33: the model kept calling `call_mcp_tool`
    /// even with eager `mcp_saisoe_*` declared, and the log could
    /// not show which server/tool it asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub call_mcp_tool_calls: Vec<String>,
    /// Set when the proxy loop guard stopped a turn: the repeated
    /// tool name and how many identical calls preceded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_guard_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_guard_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_url_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// For saisoe-ctl reports: true only when the report carried a
    /// token the daemon recognises. An "empty token" report is
    /// necessarily unverified — that is the failure it reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
}

impl AgyDiagEntry {
    fn blank(seq: u64, kind: &str) -> Self {
        Self {
            seq,
            ts: Utc::now(),
            kind: kind.to_string(),
            route: None,
            stream: None,
            instruction_mode: None,
            declared_tools: Vec::new(),
            saisoe_eager_declared: None,
            call_mcp_tool_declared: None,
            function_responses: Vec::new(),
            status: None,
            has_function_call: None,
            function_call_names: Vec::new(),
            call_mcp_tool_calls: Vec::new(),
            loop_guard_tool: None,
            loop_guard_count: None,
            token_present: None,
            session_id_present: None,
            daemon_url_present: None,
            engine: None,
            verified: None,
        }
    }

    /// One human-readable line for the phone log viewer / screenshot.
    pub fn line(&self) -> String {
        let when = self
            .ts
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S %:z");
        let mut out = format!("#{} {when} {}", self.seq, self.kind);
        if let Some(route) = &self.route {
            out.push_str(&format!(" route={route}"));
        }
        match self.kind.as_str() {
            "gemini_request" => {
                if let Some(stream) = self.stream {
                    out.push_str(&format!(" stream={stream}"));
                }
                if let Some(mode) = &self.instruction_mode {
                    out.push_str(&format!(" instruction={mode}"));
                }
                out.push_str(&format!(
                    " mcp_saisoe_*={} call_mcp_tool={} declared=[{}]",
                    present(self.saisoe_eager_declared),
                    present(self.call_mcp_tool_declared),
                    self.declared_tools.join(", ")
                ));
                if !self.function_responses.is_empty() {
                    out.push_str(&format!(
                        " functionResponse=[{}]",
                        self.function_responses.join(", ")
                    ));
                }
            }
            "gemini_response" => {
                out.push_str(&format!(
                    " status={} functionCall={}",
                    self.status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "-".into()),
                    match self.has_function_call {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "unknown",
                    }
                ));
                if !self.function_call_names.is_empty() {
                    out.push_str(&format!(" names=[{}]", self.function_call_names.join(", ")));
                }
                if !self.call_mcp_tool_calls.is_empty() {
                    out.push_str(&format!(
                        " call_mcp_tool=[{}]",
                        self.call_mcp_tool_calls.join(", ")
                    ));
                }
                if let (Some(tool), Some(count)) = (&self.loop_guard_tool, self.loop_guard_count)
                {
                    out.push_str(&format!(" loop_guard={tool} x{count}"));
                }
            }
            "saisoe_ctl_start" => {
                out.push_str(&format!(
                    " engine={} SAISOE_TOKEN={} session_id={} daemon_url={}",
                    self.engine.as_deref().unwrap_or("unknown"),
                    match (self.token_present, self.verified) {
                        (Some(true), Some(true)) => "present(verified)",
                        (Some(true), _) => "present(unverified)",
                        (Some(false), _) => "EMPTY(unverified report)",
                        (None, _) => "unknown",
                    },
                    present(self.session_id_present),
                    present(self.daemon_url_present),
                ));
            }
            _ => {}
        }
        out
    }
}

fn present(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "present",
        Some(false) => "absent",
        None => "unknown",
    }
}

/// Tool names come from model/engine payloads: keep only a safe
/// charset, truncate, dedupe, cap the count. Anything else (spaces,
/// newlines, a pasted secret) cannot survive into the log verbatim.
pub fn sanitize_tool_names(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if out.len() >= MAX_TOOL_NAMES {
            break;
        }
        let cleaned: String = name
            .trim()
            .chars()
            .take(MAX_TOOL_NAME_CHARS)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '*' | '/' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if !cleaned.is_empty() && !out.contains(&cleaned) {
            out.push(cleaned);
        }
    }
    out
}

/// Engine labels are allowlisted; anything else becomes `unknown`
/// rather than free text from a child process environment.
pub fn sanitize_engine(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("agy") => "agy".into(),
        Some("antigravity") => "agy".into(),
        Some("opencode") => "opencode".into(),
        Some("claude") => "claude".into(),
        Some("codex") => "codex".into(),
        _ => "unknown".into(),
    }
}

/// saisoe_ctl_start entries retained ahead of request/response
/// entries when the ring or file rotates: they are rare and carry
/// the SAISOE_TOKEN presence evidence, while a looping AGY can
/// flood hundreds of gemini_request entries in minutes.
pub const MAX_CTL_ENTRIES: usize = 20;

fn trim_entries(entries: &mut VecDeque<AgyDiagEntry>) {
    // Cap ctl entries to the newest MAX_CTL_ENTRIES.
    loop {
        let ctl: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == "saisoe_ctl_start")
            .map(|(i, _)| i)
            .collect();
        if ctl.len() <= MAX_CTL_ENTRIES {
            break;
        }
        entries.remove(ctl[0]);
    }
    // Evict oldest non-ctl first; ctl entries survive request floods.
    while entries.len() > MAX_ENTRIES {
        match entries.iter().position(|e| e.kind != "saisoe_ctl_start") {
            Some(i) => {
                entries.remove(i);
            }
            None => {
                entries.pop_front();
            }
        }
    }
}

struct Inner {
    entries: VecDeque<AgyDiagEntry>,
    next_seq: u64,
    last_unverified_ctl: Option<Instant>,
}

pub struct AgyDiagLog {
    path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl AgyDiagLog {
    /// Opens (or creates lazily on first record) the rotating log at
    /// `path`, loading the tail of any previous run so evidence
    /// survives a daemon restart. `None` = memory only (tests).
    pub fn new(path: Option<PathBuf>) -> Self {
        let mut entries: VecDeque<AgyDiagEntry> = VecDeque::new();
        if let Some(p) = &path {
            if let Ok(mut file) = std::fs::File::open(p) {
                if let Ok(meta) = file.metadata() {
                    if meta.len() > MAX_FILE_BYTES {
                        let _ = file.seek(SeekFrom::Start(meta.len() - MAX_FILE_BYTES));
                    }
                }
                let mut text = String::new();
                if file.read_to_string(&mut text).is_ok() {
                    for line in text.lines() {
                        if let Ok(entry) = serde_json::from_str::<AgyDiagEntry>(line) {
                            entries.push_back(entry);
                        }
                    }
                }
            }
            trim_entries(&mut entries);
        }
        let next_seq = entries.back().map(|e| e.seq + 1).unwrap_or(1);
        Self {
            path,
            inner: Mutex::new(Inner {
                entries,
                next_seq,
                last_unverified_ctl: None,
            }),
        }
    }

    fn push(&self, inner: &mut Inner, mut entry: AgyDiagEntry) {
        entry.seq = inner.next_seq;
        inner.next_seq += 1;
        inner.entries.push_back(entry);
        trim_entries(&mut inner.entries);
        self.persist(inner);
    }

    /// Append the newest entry; rotate (rewrite from the ring) when
    /// the file passes the byte cap. Best effort: diagnostics must
    /// never break the request path.
    fn persist(&self, inner: &Inner) {
        let Some(path) = &self.path else { return };
        let Some(last) = inner.entries.back() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(last_line) = serde_json::to_string(last) else {
            return;
        };
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size + last_line.len() as u64 + 1 > MAX_FILE_BYTES {
            // Rotate: rewrite with the newest entries that fit the
            // byte cap (the full ring of fat entries can exceed
            // it), but saisoe_ctl_start entries are kept first —
            // a request flood must not push the token-presence
            // evidence out of the file.
            let mut picked: Vec<(u64, String)> = Vec::new();
            let mut total: u64 = 0;
            let ctl_first = inner
                .entries
                .iter()
                .rev()
                .filter(|e| e.kind == "saisoe_ctl_start")
                .take(MAX_CTL_ENTRIES)
                .chain(
                    inner
                        .entries
                        .iter()
                        .rev()
                        .filter(|e| e.kind != "saisoe_ctl_start"),
                );
            for e in ctl_first {
                let Ok(line) = serde_json::to_string(e) else {
                    continue;
                };
                let cost = line.len() as u64 + 1;
                if total + cost > MAX_FILE_BYTES && !picked.is_empty() {
                    if e.kind == "saisoe_ctl_start" {
                        continue;
                    }
                    break;
                }
                total += cost;
                picked.push((e.seq, line));
            }
            picked.sort_by_key(|(seq, _)| *seq);
            let lines: Vec<String> = picked.into_iter().map(|(_, line)| line).collect();
            let mut text = lines.join("\n");
            if !text.is_empty() {
                text.push('\n');
            }
            let tmp = path.with_extension("jsonl.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                set_private(&tmp);
                let _ = std::fs::rename(&tmp, path);
            }
            return;
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{last_line}");
            set_private(path);
        }
    }

    pub fn record_request(
        &self,
        route: &str,
        stream: bool,
        declared: &[String],
        instruction_mode: &str,
        function_responses: &[String],
    ) {
        let declared = sanitize_tool_names(declared);
        let mut entry = AgyDiagEntry::blank(0, "gemini_request");
        entry.route = Some(route.to_string());
        entry.stream = Some(stream);
        entry.instruction_mode = Some(instruction_mode.to_string());
        entry.saisoe_eager_declared = Some(
            declared
                .iter()
                .any(|n| n.to_ascii_lowercase().starts_with("mcp_saisoe_")),
        );
        entry.call_mcp_tool_declared = Some(
            declared
                .iter()
                .any(|n| n.eq_ignore_ascii_case("call_mcp_tool")),
        );
        entry.declared_tools = declared;
        entry.function_responses = sanitize_tool_names(function_responses);
        let mut inner = self.inner.lock().unwrap();
        self.push(&mut inner, entry);
    }

    pub fn record_response(
        &self,
        route: &str,
        status: Option<u16>,
        has_function_call: Option<bool>,
        function_call_names: &[String],
    ) {
        self.record_response_detailed(route, status, has_function_call, function_call_names, &[], None);
    }

    /// Response entry with `call_mcp_tool` ServerName/ToolName pairs
    /// and an optional loop-guard stop `(tool, identical_count)`.
    /// Names only, sanitised like every other name in this log.
    pub fn record_response_detailed(
        &self,
        route: &str,
        status: Option<u16>,
        has_function_call: Option<bool>,
        function_call_names: &[String],
        call_mcp_tool_calls: &[String],
        loop_guard: Option<(&str, u64)>,
    ) {
        let mut entry = AgyDiagEntry::blank(0, "gemini_response");
        entry.route = Some(route.to_string());
        entry.status = status;
        entry.has_function_call = has_function_call;
        entry.function_call_names = sanitize_tool_names(function_call_names);
        entry.call_mcp_tool_calls = sanitize_tool_names(call_mcp_tool_calls);
        if let Some((tool, count)) = loop_guard {
            entry.loop_guard_tool = sanitize_tool_names(&[tool.to_string()]).into_iter().next();
            entry.loop_guard_count = Some(count);
        }
        let mut inner = self.inner.lock().unwrap();
        self.push(&mut inner, entry);
    }

    /// Records a saisoe-ctl startup report. Returns false when an
    /// unverified report was throttled away. Only presence booleans
    /// are accepted here — there is no parameter a token value
    /// could travel through.
    pub fn record_ctl_start(
        &self,
        token_present: bool,
        session_id_present: bool,
        daemon_url_present: bool,
        engine: Option<&str>,
        verified: bool,
    ) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if !verified {
            if let Some(last) = inner.last_unverified_ctl {
                if last.elapsed() < UNVERIFIED_CTL_MIN_INTERVAL {
                    return false;
                }
            }
            inner.last_unverified_ctl = Some(Instant::now());
        }
        let mut entry = AgyDiagEntry::blank(0, "saisoe_ctl_start");
        entry.token_present = Some(token_present);
        entry.session_id_present = Some(session_id_present);
        entry.daemon_url_present = Some(daemon_url_present);
        entry.engine = Some(sanitize_engine(engine));
        entry.verified = Some(verified);
        self.push(&mut inner, entry);
        true
    }

    pub fn snapshot(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let entries: Vec<Value> = inner
            .entries
            .iter()
            .map(|e| {
                let mut v = serde_json::to_value(e).unwrap_or_else(|_| json!({}));
                v["line"] = json!(e.line());
                v
            })
            .collect();
        json!({
            "capacity": MAX_ENTRIES,
            "max_file_bytes": MAX_FILE_BYTES,
            "entries": entries,
        })
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.entries.clear();
        if let Some(path) = &self.path {
            let _ = std::fs::write(path, "");
            set_private(path);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().entries.len()
    }
}

fn set_private(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_is_bounded_and_seq_keeps_counting() {
        let log = AgyDiagLog::new(None);
        for _ in 0..(MAX_ENTRIES + 5) {
            log.record_response("nine", Some(200), Some(false), &[]);
        }
        assert_eq!(log.len(), MAX_ENTRIES);
        let snap = log.snapshot();
        let entries = snap["entries"].as_array().unwrap();
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0]["seq"], json!(6));
        assert_eq!(entries[MAX_ENTRIES - 1]["seq"], json!(MAX_ENTRIES + 5));
    }

    #[test]
    fn tool_names_are_sanitised_capped_and_deduped() {
        let mut names: Vec<String> = (0..300).map(|i| format!("tool_{i}")).collect();
        names.push("tool_0".into());
        names.push("evil name\nwith secret value".into());
        names.push("x".repeat(500));
        let cleaned = sanitize_tool_names(&names);
        assert_eq!(cleaned.len(), MAX_TOOL_NAMES);
        assert!(cleaned.iter().all(|n| !n.contains(char::is_whitespace)));
        assert!(cleaned
            .iter()
            .all(|n| n.chars().count() <= MAX_TOOL_NAME_CHARS));
        let log = AgyDiagLog::new(None);
        log.record_request(
            "nine",
            true,
            &["call_mcp_tool".into(), "view_file".into()],
            "lazy_call_mcp_tool",
            &["mcp_saisoe_browser_status:ok:id_match".into()],
        );
        let snap = log.snapshot();
        let e = &snap["entries"][0];
        assert_eq!(e["saisoe_eager_declared"], json!(false));
        assert_eq!(e["call_mcp_tool_declared"], json!(true));
        assert!(e["line"]
            .as_str()
            .unwrap()
            .contains("mcp_saisoe_*=absent call_mcp_tool=present"));
    }

    #[test]
    fn response_records_mcp_dispatch_and_loop_guard_names_only() {
        let log = AgyDiagLog::new(None);
        log.record_response_detailed(
            "nine",
            Some(200),
            Some(true),
            &["mcp_saisoe_browser_status".into()],
            &["saisoe/browser_status".into()],
            None,
        );
        log.record_response_detailed(
            "nine",
            Some(200),
            Some(false),
            &[],
            &[],
            Some(("mcp_saisoe_browser_status", 10)),
        );
        let snap = log.snapshot();
        let entries = snap["entries"].as_array().unwrap();
        assert_eq!(
            entries[0]["call_mcp_tool_calls"],
            json!(["saisoe/browser_status"])
        );
        assert!(entries[0]["line"]
            .as_str()
            .unwrap()
            .contains("call_mcp_tool=[saisoe/browser_status]"));
        assert!(entries[1]["line"]
            .as_str()
            .unwrap()
            .contains("loop_guard=mcp_saisoe_browser_status x10"));
    }

    #[test]
    fn ctl_entries_survive_request_flood() {
        let log = AgyDiagLog::new(None);
        assert!(log.record_ctl_start(true, true, true, Some("agy"), true));
        // A looping AGY floods request entries (phone log v1.4.33:
        // ~100 in 3 minutes); the ctl entry must not be evicted.
        for _ in 0..(MAX_ENTRIES + 50) {
            log.record_request("nine", true, &["call_mcp_tool".into()], "eager_exact", &[]);
        }
        assert_eq!(log.len(), MAX_ENTRIES);
        let snap = log.snapshot();
        let kinds: Vec<&str> = snap["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["kind"].as_str())
            .collect();
        assert_eq!(
            kinds.iter().filter(|k| **k == "saisoe_ctl_start").count(),
            1
        );
        assert!(snap.to_string().contains("SAISOE_TOKEN=present(verified)"));
    }

    #[test]
    fn ctl_report_records_presence_only_and_throttles_unverified() {
        let log = AgyDiagLog::new(None);
        assert!(log.record_ctl_start(false, false, true, Some("agy"), false));
        // Second unverified report inside the interval is dropped.
        assert!(!log.record_ctl_start(false, false, true, Some("agy"), false));
        // Verified reports are never throttled.
        assert!(log.record_ctl_start(true, true, true, Some("agy"), true));
        assert!(log.record_ctl_start(true, true, true, Some("agy"), true));
        let snap = log.snapshot();
        let text = snap.to_string();
        assert!(text.contains("SAISOE_TOKEN=EMPTY(unverified report)"));
        assert!(text.contains("SAISOE_TOKEN=present(verified)"));
        assert_eq!(sanitize_engine(Some("whatever; rm -rf")), "unknown");
    }

    #[test]
    fn file_rotates_and_survives_reopen_and_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("agy-diagnostics.jsonl");
        let declared: Vec<String> = (0..MAX_TOOL_NAMES)
            .map(|i| format!("declared_tool_number_{i:03}"))
            .collect();
        {
            let log = AgyDiagLog::new(Some(path.clone()));
            // Enough fat entries to pass the byte cap several times.
            for _ in 0..400 {
                log.record_request("nine", true, &declared, "none_declared", &[]);
            }
            assert_eq!(log.len(), MAX_ENTRIES);
        }
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(
            size <= MAX_FILE_BYTES + 16 * 1024,
            "rotated file stays bounded, got {size}"
        );
        let log = AgyDiagLog::new(Some(path.clone()));
        assert!(log.len() > 0 && log.len() <= MAX_ENTRIES);
        log.clear();
        assert_eq!(log.len(), 0);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    }
}
