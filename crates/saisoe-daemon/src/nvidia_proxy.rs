//! NVIDIA NIM backup for the 9router preset.
//!
//! When NVIDIA keys + a model are saved in Settings, engines are pointed at
//! this daemon proxy (`<daemon_url>/proxy`) instead of straight at 9router.
//! The proxy first passes the request through to 9router in the client's own
//! format (Anthropic Messages, OpenAI Chat Completions, or OpenAI Responses),
//! streaming the reply back untouched. Only when 9router answers 429/5xx or
//! cannot be reached before the first byte does it fall back to hosted NVIDIA
//! NIM, which speaks OpenAI Chat Completions only
//! (`https://integrate.api.nvidia.com/v1`, ~40 RPM per key on the free tier).
//! Requests and replies are translated between formats, including streaming
//! SSE and tool calls. NVIDIA keys rotate round-robin; a key that answers
//! 429/401/403 cools down for a minute while the next key is tried.
//!
//! NVIDIA keys live only in daemon secrets: they are never written to engine
//! config files, never put in an engine environment, and never logged.

use crate::agy_diag::AgyDiagLog;
use crate::state::AppState;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const KEY_NVIDIA_API_KEYS: &str = "NVIDIA_API_KEYS";
pub const KEY_NVIDIA_MODEL: &str = "NVIDIA_MODEL";
pub const NVIDIA_BASE_URL: &str = "https://integrate.api.nvidia.com/v1";
const KEY_COOLDOWN: Duration = Duration::from_secs(60);
const PRIMARY_TIMEOUT: Duration = Duration::from_secs(120);
/// Local GGUF inference on a phone is slow: prompt processing alone
/// (Claude Code sends ~15k tokens) can take minutes before the first
/// token, and a full non-streaming reply longer. The offline route
/// therefore gets a much longer first-byte/body/idle budget. Cloud
/// routes (9router/NVIDIA) keep PRIMARY_TIMEOUT unchanged.
pub const OFFLINE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaPreset {
    pub keys: Vec<String>,
    pub model: String,
}

impl NvidiaPreset {
    pub fn is_active(&self) -> bool {
        !self.keys.is_empty() && !self.model.is_empty()
    }
}

/// Parses the saved key list: one key per line (commas also accepted),
/// trimmed, blanks dropped, duplicates removed keeping first occurrence.
pub fn parse_keys(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(['\n', '\r', ',']) {
        let key = part.trim();
        if !key.is_empty() && !out.iter().any(|k| k == key) {
            out.push(key.to_string());
        }
    }
    out
}

pub fn nvidia_from_secrets(secrets: &HashMap<String, String>) -> Option<NvidiaPreset> {
    let keys = parse_keys(
        secrets
            .get(KEY_NVIDIA_API_KEYS)
            .map(String::as_str)
            .unwrap_or_default(),
    );
    let model = secrets
        .get(KEY_NVIDIA_MODEL)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if keys.is_empty() && model.is_empty() {
        None
    } else {
        Some(NvidiaPreset { keys, model })
    }
}

/// Round-robin order plus per-key cooldown for the NVIDIA key list.
#[derive(Default)]
pub struct KeyPool {
    inner: Mutex<PoolInner>,
}

#[derive(Default)]
struct PoolInner {
    next: usize,
    cooldown_until: HashMap<String, Instant>,
}

impl KeyPool {
    /// Keys in the order to try them: round-robin starting point, keys still
    /// cooling down moved to the end. Advances the round-robin cursor.
    pub fn order(&self, keys: &[String], now: Instant) -> Vec<String> {
        if keys.is_empty() {
            return Vec::new();
        }
        let mut inner = self.inner.lock().unwrap();
        let start = inner.next % keys.len();
        inner.next = inner.next.wrapping_add(1);
        let rotated: Vec<String> = (0..keys.len())
            .map(|i| keys[(start + i) % keys.len()].clone())
            .collect();
        let (ready, cooling): (Vec<String>, Vec<String>) = rotated.into_iter().partition(|k| {
            inner
                .cooldown_until
                .get(k)
                .is_none_or(|until| *until <= now)
        });
        ready.into_iter().chain(cooling).collect()
    }

    pub fn cooldown(&self, key: &str, now: Instant) {
        self.inner
            .lock()
            .unwrap()
            .cooldown_until
            .insert(key.to_string(), now + KEY_COOLDOWN);
    }

    pub fn is_cooling(&self, key: &str, now: Instant) -> bool {
        self.inner
            .lock()
            .unwrap()
            .cooldown_until
            .get(key)
            .is_some_and(|until| *until > now)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyFormat {
    Anthropic,
    Chat,
    Responses,
}

impl ProxyFormat {
    fn primary_path(self) -> &'static str {
        match self {
            ProxyFormat::Anthropic => "/v1/messages",
            ProxyFormat::Chat => "/v1/chat/completions",
            ProxyFormat::Responses => "/v1/responses",
        }
    }
}

fn error_response(format: ProxyFormat, status: StatusCode, message: &str) -> Response {
    let body = match format {
        ProxyFormat::Anthropic => json!({
            "type": "error",
            "error": { "type": "api_error", "message": message }
        }),
        ProxyFormat::Chat | ProxyFormat::Responses => json!({
            "error": { "message": message, "type": "api_error", "code": status.as_u16() }
        }),
    };
    (status, Json(body)).into_response()
}

/// llama-server context-overflow error, translated for the user.
/// Shapes seen from llama.cpp:
/// `{"error":{"code":400,"message":"request (8507 tokens) exceeds
/// the available context size (4096 tokens), try increasing it",
/// "type":"exceed_context_size_error","n_prompt_tokens":8507,
/// "n_ctx":4096}}`. Returns (needed, installed) token counts when
/// the body really is a context-overflow error.
pub fn parse_context_error(body: &Value) -> Option<(Option<u64>, Option<u64>)> {
    let err = body.get("error").unwrap_or(body);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let kind = err
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let is_context = kind.contains("exceed_context")
        || kind.contains("context_length")
        || (message.contains("context")
            && (message.contains("exceed")
                || message.contains("too long")
                || message.contains("too large")));
    if !is_context {
        return None;
    }
    let needed = err
        .get("n_prompt_tokens")
        .and_then(Value::as_u64)
        .or_else(|| err.get("n_tokens").and_then(Value::as_u64));
    let installed = err.get("n_ctx").and_then(Value::as_u64);
    if needed.is_some() || installed.is_some() {
        return Some((needed, installed));
    }
    // Fall back to the numbers in "... (8507 tokens) exceeds the
    // available context size (4096 tokens) ...": first is needed,
    // second is installed.
    let numbers: Vec<u64> = message
        .split(|c: char| !c.is_ascii_digit())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .collect();
    Some((numbers.first().copied(), numbers.get(1).copied()))
}

/// User-facing (Indonesian) context-overflow message naming the
/// installed vs needed context and the fix, or None when `body` is
/// not a context-overflow error. `configured_ctx` fills in the
/// installed size when llama-server did not report it.
pub fn context_error_message(body: &Value, configured_ctx: u32) -> Option<String> {
    let (needed, installed) = parse_context_error(body)?;
    let installed = installed.unwrap_or(u64::from(configured_ctx));
    let needed_text = needed
        .map(|n| format!("request butuh {n} token"))
        .unwrap_or_else(|| "request melebihi konteks".to_string());
    Some(format!(
        "Konteks model lokal kepanjangan: {needed_text}, tapi llama-server jalan dengan konteks {installed} token. Naikkan konteks di Settings -> Models -> Offline (GGUF) (mis. 16384) lalu Stop/Start lagi, atau pilih model GGUF yang lebih kecil / pendekkan prompt."
    ))
}

fn gemini_error_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({
            "error": { "code": status.as_u16(), "message": message, "status": "INVALID_ARGUMENT" }
        })),
    )
        .into_response()
}

/// Constant-time-ish equality for credential comparison.
fn secret_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn presented_key(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(rest) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
        {
            let t = rest.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    if let Some(v) = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()) {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

// ---- request translation to OpenAI Chat Completions ----

fn text_of_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| {
                if b.get("type").and_then(Value::as_str) == Some("text") {
                    b.get("text").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Anthropic Messages request -> Chat Completions request.
/// Thinking blocks are dropped; tool_use/tool_result map to tool_calls/tool.
pub fn anthropic_to_chat(body: &Value, model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(system) = body.get("system") {
        let text = text_of_content(system);
        if !text.is_empty() {
            messages.push(json!({ "role": "system", "content": text }));
        }
    }
    if let Some(items) = body.get("messages").and_then(Value::as_array) {
        for item in items {
            let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
            match item.get("content") {
                Some(Value::String(text)) => {
                    messages.push(json!({ "role": role, "content": text }));
                }
                Some(Value::Array(blocks)) => {
                    let mut text = String::new();
                    let mut tool_calls: Vec<Value> = Vec::new();
                    let mut tool_results: Vec<Value> = Vec::new();
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = block.get("text").and_then(Value::as_str) {
                                    text.push_str(t);
                                }
                            }
                            Some("tool_use") => {
                                tool_calls.push(json!({
                                    "id": block.get("id").cloned().unwrap_or(json!("call")),
                                    "type": "function",
                                    "function": {
                                        "name": block.get("name").cloned().unwrap_or(json!("")),
                                        "arguments": block.get("input")
                                            .map(|v| v.to_string())
                                            .unwrap_or_else(|| "{}".into())
                                    }
                                }));
                            }
                            Some("tool_result") => {
                                tool_results.push(json!({
                                    "role": "tool",
                                    "tool_call_id": block.get("tool_use_id").cloned().unwrap_or(json!("call")),
                                    "content": block.get("content").map(text_of_content).unwrap_or_default()
                                }));
                            }
                            // thinking / redacted_thinking / images: dropped safely.
                            _ => {}
                        }
                    }
                    if role == "assistant" && (!text.is_empty() || !tool_calls.is_empty()) {
                        let mut msg = Map::new();
                        msg.insert("role".into(), json!("assistant"));
                        msg.insert(
                            "content".into(),
                            if text.is_empty() {
                                Value::Null
                            } else {
                                json!(text)
                            },
                        );
                        if !tool_calls.is_empty() {
                            msg.insert("tool_calls".into(), Value::Array(tool_calls));
                        }
                        messages.push(Value::Object(msg));
                    } else if role != "assistant" && !text.is_empty() {
                        messages.push(json!({ "role": role, "content": text }));
                    }
                    messages.extend(tool_results);
                }
                _ => {}
            }
        }
    }
    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("messages".into(), Value::Array(messages));
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        let mapped: Vec<Value> = tools
            .iter()
            .filter(|t| t.get("name").is_some())
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.get("name").cloned().unwrap_or(json!("")),
                        "description": t.get("description").cloned().unwrap_or(json!("")),
                        "parameters": t.get("input_schema").cloned().unwrap_or(json!({"type":"object","properties":{}}))
                    }
                })
            })
            .collect();
        if !mapped.is_empty() {
            out.insert("tools".into(), Value::Array(mapped));
        }
    }
    if let Some(choice) = body.get("tool_choice") {
        let mapped = match choice.get("type").and_then(Value::as_str) {
            Some("any") => json!("required"),
            Some("tool") => json!({
                "type": "function",
                "function": { "name": choice.get("name").cloned().unwrap_or(json!("")) }
            }),
            Some("none") => json!("none"),
            _ => json!("auto"),
        };
        out.insert("tool_choice".into(), mapped);
    }
    copy_common_params(body, &mut out);
    Value::Object(out)
}

/// OpenAI Responses request -> Chat Completions request.
pub fn responses_to_chat(body: &Value, model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(instructions) = body.get("instructions").and_then(Value::as_str) {
        if !instructions.is_empty() {
            messages.push(json!({ "role": "system", "content": instructions }));
        }
    }
    match body.get("input") {
        Some(Value::String(text)) => {
            messages.push(json!({ "role": "user", "content": text }));
        }
        Some(Value::Array(items)) => {
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("function_call") => {
                        messages.push(json!({
                            "role": "assistant",
                            "content": Value::Null,
                            "tool_calls": [{
                                "id": item.get("call_id").cloned()
                                    .or_else(|| item.get("id").cloned())
                                    .unwrap_or(json!("call")),
                                "type": "function",
                                "function": {
                                    "name": item.get("name").cloned().unwrap_or(json!("")),
                                    "arguments": item.get("arguments").cloned().unwrap_or(json!("{}"))
                                }
                            }]
                        }));
                    }
                    Some("function_call_output") => {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": item.get("call_id").cloned().unwrap_or(json!("call")),
                            "content": item.get("output").map(text_of_content).unwrap_or_default()
                        }));
                    }
                    Some("reasoning") => {}
                    _ => {
                        let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        let text = item
                            .get("content")
                            .map(|c| match c {
                                Value::String(s) => s.clone(),
                                Value::Array(parts) => parts
                                    .iter()
                                    .filter_map(|p| {
                                        p.get("text").and_then(Value::as_str).map(str::to_string)
                                    })
                                    .collect::<Vec<_>>()
                                    .join(""),
                                _ => String::new(),
                            })
                            .unwrap_or_default();
                        if !text.is_empty() {
                            let role = if role == "developer" { "system" } else { role };
                            messages.push(json!({ "role": role, "content": text }));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("messages".into(), Value::Array(messages));
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        let mapped: Vec<Value> = tools
            .iter()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("function"))
            .map(|t| {
                // Responses tools are flat; Chat tools nest under "function".
                if let Some(f) = t.get("function") {
                    json!({ "type": "function", "function": f })
                } else {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.get("name").cloned().unwrap_or(json!("")),
                            "description": t.get("description").cloned().unwrap_or(json!("")),
                            "parameters": t.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))
                        }
                    })
                }
            })
            .collect();
        if !mapped.is_empty() {
            out.insert("tools".into(), Value::Array(mapped));
        }
    }
    if let Some(choice) = body.get("tool_choice") {
        out.insert("tool_choice".into(), choice.clone());
    }
    if let Some(max) = body.get("max_output_tokens") {
        out.insert("max_tokens".into(), max.clone());
    }
    copy_common_params(body, &mut out);
    Value::Object(out)
}

/// Chat Completions request -> same, with the NVIDIA model substituted and
/// only fields hosted NIM understands kept.
pub fn chat_to_chat(body: &Value, model: &str) -> Value {
    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    for key in [
        "messages",
        "tools",
        "tool_choice",
        "temperature",
        "top_p",
        "max_tokens",
        "max_completion_tokens",
        "stop",
        "presence_penalty",
        "frequency_penalty",
        "seed",
    ] {
        if let Some(v) = body.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    Value::Object(out)
}

fn copy_common_params(body: &Value, out: &mut Map<String, Value>) {
    for key in ["temperature", "top_p", "stop"] {
        if let Some(v) = body.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    if let Some(max) = body.get("max_tokens") {
        out.entry("max_tokens".to_string())
            .or_insert_with(|| max.clone());
    }
}

pub fn to_chat_request(format: ProxyFormat, body: &Value, model: &str) -> Value {
    match format {
        ProxyFormat::Anthropic => anthropic_to_chat(body, model),
        ProxyFormat::Chat => chat_to_chat(body, model),
        ProxyFormat::Responses => responses_to_chat(body, model),
    }
}

// ---- response translation from Chat Completions ----

fn chat_message(chat: &Value) -> &Value {
    chat.pointer("/choices/0/message").unwrap_or(&Value::Null)
}

fn chat_finish_reason(chat: &Value) -> &str {
    chat.pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop")
}

fn anthropic_stop_reason(finish: &str, has_tools: bool) -> &'static str {
    if has_tools || finish == "tool_calls" {
        "tool_use"
    } else if finish == "length" {
        "max_tokens"
    } else {
        "end_turn"
    }
}

fn usage_pair(chat: &Value) -> (u64, u64) {
    (
        chat.pointer("/usage/prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        chat.pointer("/usage/completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    )
}

pub fn chat_to_anthropic(chat: &Value, request_model: &str) -> Value {
    let msg = chat_message(chat);
    let mut content: Vec<Value> = Vec::new();
    if let Some(text) = msg.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            content.push(json!({ "type": "text", "text": text }));
        }
    }
    let mut has_tools = false;
    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            has_tools = true;
            let args = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            content.push(json!({
                "type": "tool_use",
                "id": call.get("id").cloned().unwrap_or(json!("call")),
                "name": call.pointer("/function/name").cloned().unwrap_or(json!("")),
                "input": serde_json::from_str::<Value>(args).unwrap_or(json!({}))
            }));
        }
    }
    if content.is_empty() {
        content.push(json!({ "type": "text", "text": "" }));
    }
    let (input_tokens, output_tokens) = usage_pair(chat);
    json!({
        "id": chat.get("id").cloned().unwrap_or(json!("msg_nvidia_backup")),
        "type": "message",
        "role": "assistant",
        "model": request_model,
        "content": content,
        "stop_reason": anthropic_stop_reason(chat_finish_reason(chat), has_tools),
        "stop_sequence": Value::Null,
        "usage": { "input_tokens": input_tokens, "output_tokens": output_tokens }
    })
}

pub fn chat_to_responses(chat: &Value, request_model: &str) -> Value {
    let msg = chat_message(chat);
    let mut output: Vec<Value> = Vec::new();
    if let Some(text) = msg.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            output.push(json!({
                "type": "message",
                "id": "msg_nvidia_backup",
                "status": "completed",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": text, "annotations": [] }]
            }));
        }
    }
    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            output.push(json!({
                "type": "function_call",
                "id": call.get("id").cloned().unwrap_or(json!("call")),
                "call_id": call.get("id").cloned().unwrap_or(json!("call")),
                "name": call.pointer("/function/name").cloned().unwrap_or(json!("")),
                "arguments": call.pointer("/function/arguments").cloned().unwrap_or(json!("{}")),
                "status": "completed"
            }));
        }
    }
    let (input_tokens, output_tokens) = usage_pair(chat);
    json!({
        "id": chat.get("id").cloned().unwrap_or(json!("resp_nvidia_backup")),
        "object": "response",
        "status": "completed",
        "model": request_model,
        "output": output,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens
        }
    })
}

pub fn from_chat_response(format: ProxyFormat, chat: &Value, request_model: &str) -> Value {
    match format {
        ProxyFormat::Anthropic => chat_to_anthropic(chat, request_model),
        ProxyFormat::Chat => chat.clone(),
        ProxyFormat::Responses => chat_to_responses(chat, request_model),
    }
}

// ---- streaming translation (Chat SSE chunks -> client format SSE) ----

fn sse_event(event: Option<&str>, data: &Value) -> String {
    match event {
        Some(name) => format!("event: {name}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

#[derive(Default)]
struct ToolAccum {
    id: String,
    name: String,
    arguments: String,
    started: bool,
}

/// Translates streamed Chat chunks into the Anthropic event sequence:
/// message_start, content_block_start/delta/stop, message_delta, message_stop.
pub struct AnthropicStream {
    request_model: String,
    started: bool,
    next_block: usize,
    text_block: Option<usize>,
    tool_blocks: HashMap<usize, (usize, ToolAccum)>,
    finish_reason: String,
    input_tokens: u64,
    output_tokens: u64,
    finished: bool,
}

impl AnthropicStream {
    pub fn new(request_model: &str) -> Self {
        Self {
            request_model: request_model.to_string(),
            started: false,
            next_block: 0,
            text_block: None,
            tool_blocks: HashMap::new(),
            finish_reason: "stop".into(),
            input_tokens: 0,
            output_tokens: 0,
            finished: false,
        }
    }

    fn ensure_started(&mut self, out: &mut Vec<String>) {
        if !self.started {
            self.started = true;
            out.push(sse_event(
                Some("message_start"),
                &json!({
                    "type": "message_start",
                    "message": {
                        "id": "msg_nvidia_backup",
                        "type": "message",
                        "role": "assistant",
                        "model": self.request_model,
                        "content": [],
                        "stop_reason": Value::Null,
                        "stop_sequence": Value::Null,
                        "usage": { "input_tokens": 0, "output_tokens": 0 }
                    }
                }),
            ));
        }
    }

    fn close_text_block(&mut self, out: &mut Vec<String>) {
        if let Some(index) = self.text_block.take() {
            out.push(sse_event(
                Some("content_block_stop"),
                &json!({ "type": "content_block_stop", "index": index }),
            ));
        }
    }

    pub fn feed(&mut self, chunk: &Value) -> Vec<String> {
        let mut out = Vec::new();
        self.ensure_started(&mut out);
        if let Some(usage) = chunk.get("usage") {
            if let Some(v) = usage.get("prompt_tokens").and_then(Value::as_u64) {
                self.input_tokens = v;
            }
            if let Some(v) = usage.get("completion_tokens").and_then(Value::as_u64) {
                self.output_tokens = v;
            }
        }
        let delta = chunk
            .pointer("/choices/0/delta")
            .cloned()
            .unwrap_or(json!({}));
        if let Some(reason) = chunk
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
        {
            self.finish_reason = reason.to_string();
        }
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                let index = match self.text_block {
                    Some(i) => i,
                    None => {
                        let i = self.next_block;
                        self.next_block += 1;
                        self.text_block = Some(i);
                        out.push(sse_event(
                            Some("content_block_start"),
                            &json!({
                                "type": "content_block_start",
                                "index": i,
                                "content_block": { "type": "text", "text": "" }
                            }),
                        ));
                        i
                    }
                };
                out.push(sse_event(
                    Some("content_block_delta"),
                    &json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": { "type": "text_delta", "text": text }
                    }),
                ));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let slot = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if !self.tool_blocks.contains_key(&slot) {
                    self.close_text_block(&mut out);
                    let index = self.next_block;
                    self.next_block += 1;
                    self.tool_blocks.insert(slot, (index, ToolAccum::default()));
                }
                let (index, accum) = self.tool_blocks.get_mut(&slot).unwrap();
                let index = *index;
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        accum.id = id.to_string();
                    }
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    if !name.is_empty() {
                        accum.name = name.to_string();
                    }
                }
                if !accum.started && !accum.name.is_empty() {
                    accum.started = true;
                    out.push(sse_event(
                        Some("content_block_start"),
                        &json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": {
                                "type": "tool_use",
                                "id": if accum.id.is_empty() { "call".to_string() } else { accum.id.clone() },
                                "name": accum.name,
                                "input": {}
                            }
                        }),
                    ));
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    if !args.is_empty() {
                        accum.arguments.push_str(args);
                        if accum.started {
                            out.push(sse_event(
                                Some("content_block_delta"),
                                &json!({
                                    "type": "content_block_delta",
                                    "index": index,
                                    "delta": { "type": "input_json_delta", "partial_json": args }
                                }),
                            ));
                        }
                    }
                }
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut out = Vec::new();
        self.ensure_started(&mut out);
        self.close_text_block(&mut out);
        let mut tool_indexes: Vec<usize> = self
            .tool_blocks
            .values()
            .filter(|(_, a)| a.started)
            .map(|(i, _)| *i)
            .collect();
        tool_indexes.sort_unstable();
        for index in tool_indexes {
            out.push(sse_event(
                Some("content_block_stop"),
                &json!({ "type": "content_block_stop", "index": index }),
            ));
        }
        let has_tools = self.tool_blocks.values().any(|(_, a)| a.started);
        out.push(sse_event(
            Some("message_delta"),
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": anthropic_stop_reason(&self.finish_reason, has_tools),
                    "stop_sequence": Value::Null
                },
                "usage": { "input_tokens": self.input_tokens, "output_tokens": self.output_tokens }
            }),
        ));
        out.push(sse_event(
            Some("message_stop"),
            &json!({ "type": "message_stop" }),
        ));
        out
    }
}

/// Translates streamed Chat chunks into Responses events sufficient for Codex:
/// response.created, output_item/content_part added, output_text deltas,
/// function_call_arguments deltas, and response.completed with full output.
pub struct ResponsesStream {
    request_model: String,
    started: bool,
    text: String,
    text_item_started: bool,
    tools: HashMap<usize, ToolAccum>,
    tool_order: Vec<usize>,
    input_tokens: u64,
    output_tokens: u64,
    finished: bool,
}

impl ResponsesStream {
    pub fn new(request_model: &str) -> Self {
        Self {
            request_model: request_model.to_string(),
            started: false,
            text: String::new(),
            text_item_started: false,
            tools: HashMap::new(),
            tool_order: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            finished: false,
        }
    }

    fn response_object(&self, status: &str, output: Vec<Value>) -> Value {
        json!({
            "id": "resp_nvidia_backup",
            "object": "response",
            "status": status,
            "model": self.request_model,
            "output": output,
            "usage": {
                "input_tokens": self.input_tokens,
                "output_tokens": self.output_tokens,
                "total_tokens": self.input_tokens + self.output_tokens
            }
        })
    }

    fn ensure_started(&mut self, out: &mut Vec<String>) {
        if !self.started {
            self.started = true;
            out.push(sse_event(
                Some("response.created"),
                &json!({
                    "type": "response.created",
                    "response": self.response_object("in_progress", Vec::new())
                }),
            ));
        }
    }

    pub fn feed(&mut self, chunk: &Value) -> Vec<String> {
        let mut out = Vec::new();
        self.ensure_started(&mut out);
        if let Some(usage) = chunk.get("usage") {
            if let Some(v) = usage.get("prompt_tokens").and_then(Value::as_u64) {
                self.input_tokens = v;
            }
            if let Some(v) = usage.get("completion_tokens").and_then(Value::as_u64) {
                self.output_tokens = v;
            }
        }
        let delta = chunk
            .pointer("/choices/0/delta")
            .cloned()
            .unwrap_or(json!({}));
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                if !self.text_item_started {
                    self.text_item_started = true;
                    out.push(sse_event(
                        Some("response.output_item.added"),
                        &json!({
                            "type": "response.output_item.added",
                            "output_index": 0,
                            "item": {
                                "type": "message", "id": "msg_nvidia_backup",
                                "status": "in_progress", "role": "assistant", "content": []
                            }
                        }),
                    ));
                    out.push(sse_event(
                        Some("response.content_part.added"),
                        &json!({
                            "type": "response.content_part.added",
                            "item_id": "msg_nvidia_backup",
                            "output_index": 0,
                            "content_index": 0,
                            "part": { "type": "output_text", "text": "", "annotations": [] }
                        }),
                    ));
                }
                self.text.push_str(text);
                out.push(sse_event(
                    Some("response.output_text.delta"),
                    &json!({
                        "type": "response.output_text.delta",
                        "item_id": "msg_nvidia_backup",
                        "output_index": 0,
                        "content_index": 0,
                        "delta": text
                    }),
                ));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let slot = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if !self.tools.contains_key(&slot) {
                    self.tools.insert(slot, ToolAccum::default());
                    self.tool_order.push(slot);
                }
                let accum = self.tools.get_mut(&slot).unwrap();
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        accum.id = id.to_string();
                    }
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    if !name.is_empty() {
                        accum.name = name.to_string();
                    }
                }
                let output_index = usize::from(self.text_item_started)
                    + self.tool_order.iter().position(|s| *s == slot).unwrap_or(0);
                if !accum.started && !accum.name.is_empty() {
                    accum.started = true;
                    out.push(sse_event(
                        Some("response.output_item.added"),
                        &json!({
                            "type": "response.output_item.added",
                            "output_index": output_index,
                            "item": {
                                "type": "function_call",
                                "id": if accum.id.is_empty() { "call".to_string() } else { accum.id.clone() },
                                "call_id": if accum.id.is_empty() { "call".to_string() } else { accum.id.clone() },
                                "name": accum.name,
                                "arguments": "",
                                "status": "in_progress"
                            }
                        }),
                    ));
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    if !args.is_empty() {
                        accum.arguments.push_str(args);
                        if accum.started {
                            out.push(sse_event(
                                Some("response.function_call_arguments.delta"),
                                &json!({
                                    "type": "response.function_call_arguments.delta",
                                    "item_id": if accum.id.is_empty() { "call".to_string() } else { accum.id.clone() },
                                    "output_index": output_index,
                                    "delta": args
                                }),
                            ));
                        }
                    }
                }
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut out = Vec::new();
        self.ensure_started(&mut out);
        let mut output: Vec<Value> = Vec::new();
        if self.text_item_started {
            out.push(sse_event(
                Some("response.output_text.done"),
                &json!({
                    "type": "response.output_text.done",
                    "item_id": "msg_nvidia_backup",
                    "output_index": 0,
                    "content_index": 0,
                    "text": self.text
                }),
            ));
            let item = json!({
                "type": "message", "id": "msg_nvidia_backup", "status": "completed",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": self.text, "annotations": [] }]
            });
            out.push(sse_event(
                Some("response.output_item.done"),
                &json!({
                    "type": "response.output_item.done",
                    "output_index": 0,
                    "item": item
                }),
            ));
            output.push(item);
        }
        for (pos, slot) in self.tool_order.clone().into_iter().enumerate() {
            let accum = &self.tools[&slot];
            if !accum.started {
                continue;
            }
            let output_index = usize::from(self.text_item_started) + pos;
            let id = if accum.id.is_empty() {
                "call".to_string()
            } else {
                accum.id.clone()
            };
            out.push(sse_event(
                Some("response.function_call_arguments.done"),
                &json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": id,
                    "output_index": output_index,
                    "arguments": accum.arguments
                }),
            ));
            let item = json!({
                "type": "function_call", "id": id, "call_id": id,
                "name": accum.name, "arguments": accum.arguments, "status": "completed"
            });
            out.push(sse_event(
                Some("response.output_item.done"),
                &json!({
                    "type": "response.output_item.done",
                    "output_index": output_index,
                    "item": item
                }),
            ));
            output.push(item);
        }
        out.push(sse_event(
            Some("response.completed"),
            &json!({
                "type": "response.completed",
                "response": self.response_object("completed", output)
            }),
        ));
        out
    }
}

enum StreamTranslator {
    Anthropic(AnthropicStream),
    Responses(ResponsesStream),
    Chat,
}

impl StreamTranslator {
    fn feed(&mut self, chunk: &Value) -> Vec<String> {
        match self {
            StreamTranslator::Anthropic(t) => t.feed(chunk),
            StreamTranslator::Responses(t) => t.feed(chunk),
            StreamTranslator::Chat => vec![sse_event(None, chunk)],
        }
    }
    fn finish(&mut self) -> Vec<String> {
        match self {
            StreamTranslator::Anthropic(t) => t.finish(),
            StreamTranslator::Responses(t) => t.finish(),
            StreamTranslator::Chat => vec!["data: [DONE]\n\n".to_string()],
        }
    }
}

// ---- HTTP handlers ----

struct ProxyContext {
    preset: crate::nine_router::NineRouterPreset,
    nvidia: Option<NvidiaPreset>,
    /// nine | offline | combo | combo_offline (Settings -> Models).
    mode: String,
    offline_model: String,
    /// Effective llama-server context from Settings (for error
    /// messages and the offline model catalog).
    offline_ctx: u32,
    /// Downloaded GGUF model names (size > 0), for the offline
    /// model picker/catalog.
    offline_models: Vec<String>,
    /// Random per-install key (offline::api_key); also llama-server's
    /// --api-key. Never logged.
    offline_key: String,
}

/// Upstreams the proxy may try, in order, for a routing mode.
/// Offline-only NEVER falls back to NVIDIA/cloud. Pure for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upstream {
    NineRouter,
    Offline,
    Nvidia,
}

pub fn route_plan(mode: &str, nvidia_configured: bool) -> Vec<Upstream> {
    let nvidia = if nvidia_configured {
        vec![Upstream::Nvidia]
    } else {
        vec![]
    };
    match mode {
        "offline" => vec![Upstream::Offline],
        "combo" => {
            let mut v = vec![Upstream::NineRouter, Upstream::Offline];
            v.extend(nvidia);
            v
        }
        "combo_offline" => {
            let mut v = vec![Upstream::Offline, Upstream::NineRouter];
            v.extend(nvidia);
            v
        }
        _ => {
            let mut v = vec![Upstream::NineRouter];
            v.extend(nvidia);
            v
        }
    }
}

/// A 9router error kept verbatim (status + body) so it can be returned
/// unchanged when no fallback answers.
pub struct PreservedError {
    status: StatusCode,
    content_type: String,
    body: Bytes,
}

impl PreservedError {
    pub fn into_response(self) -> Response {
        Response::builder()
            .status(self.status)
            .header(header::CONTENT_TYPE, self.content_type)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(self.body))
            .unwrap_or_else(|_| {
                error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
            })
    }
}

async fn proxy_context(state: &AppState, headers: &HeaderMap) -> Result<ProxyContext, Response> {
    if !state.auth.verify_host_and_origin(headers) {
        return Err(error_response(
            ProxyFormat::Chat,
            StatusCode::FORBIDDEN,
            "forbidden host or origin",
        ));
    }
    let secrets = state.secrets_snapshot().await;
    let mode = crate::offline::routing_mode(&secrets);
    let offline_model = secrets
        .get(crate::offline::KEY_OFFLINE_MODEL)
        .cloned()
        .unwrap_or_default();
    let preset = crate::nine_router::preset_from_secrets(&secrets)
        .ok()
        .flatten()
        .filter(|p| p.is_active());
    let presented = presented_key(headers).unwrap_or_default();
    let authorized = state.auth.verify_token(&presented)
        || preset
            .as_ref()
            .is_some_and(|p| secret_eq(&presented, &p.api_key))
        || (mode != "nine"
            && crate::offline::api_key(&state.prefix_dir)
                .is_ok_and(|k| crate::offline::api_key_matches(&presented, &k)));
    if !authorized {
        return Err(error_response(
            ProxyFormat::Chat,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
        ));
    }
    // Offline-only routing needs no 9router preset at all.
    let preset = match preset {
        Some(p) => p,
        None if mode != "nine" && !offline_model.is_empty() => {
            crate::nine_router::NineRouterPreset {
                root: format!("http://127.0.0.1:{}", crate::offline::OFFLINE_PORT),
                api_key: crate::offline::api_key(&state.prefix_dir).unwrap_or_default(),
                model: offline_model.clone(),
                proxy_root: None,
                agy_proxy_root: None,
                agy_model: offline_model.clone(),
                agy_builtin: crate::nine_router::agy_builtin_from_secrets(&secrets),
            }
        }
        None => {
            return Err(error_response(
                ProxyFormat::Chat,
                StatusCode::SERVICE_UNAVAILABLE,
                "9router preset is not configured",
            ));
        }
    };
    let downloaded: Vec<_> = crate::offline::list_models(&state.prefix_dir)
        .into_iter()
        .filter(|m| m.size > 0)
        .collect();
    let reference_size = downloaded
        .iter()
        .find(|m| m.name == offline_model)
        .map(|m| m.size)
        .unwrap_or(0);
    // The running server's actual context wins over the setting:
    // catalogs and error messages must describe what is installed.
    let offline_ctx = match crate::offline::running_context(&state.offline_service).await {
        Some(running) => running,
        None => crate::offline::effective_context(
            crate::offline::configured_context(&secrets),
            reference_size,
            crate::offline::ram_mb().1,
        ),
    };
    let offline_models = downloaded.into_iter().map(|m| m.name).collect();
    Ok(ProxyContext {
        preset,
        // Offline-only must never fall back to NVIDIA/cloud, even when
        // a backup is configured.
        nvidia: if mode == "offline" {
            None
        } else {
            nvidia_from_secrets(&secrets).filter(|n| n.is_active())
        },
        mode,
        offline_model,
        offline_ctx,
        offline_models,
        offline_key: crate::offline::api_key(&state.prefix_dir).unwrap_or_default(),
    })
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn passthrough_response(resp: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| {
            error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
        })
}

struct SseState {
    stream:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    buffer: String,
    translator: StreamTranslator,
    pending: VecDeque<String>,
    upstream_done: bool,
    finished: bool,
    /// Max gap between upstream chunks before giving up. Set only
    /// for the local GGUF route (phone inference); cloud streams
    /// keep no extra idle limit.
    idle_timeout: Option<Duration>,
}

fn translated_stream_response(
    resp: reqwest::Response,
    format: ProxyFormat,
    request_model: &str,
) -> Response {
    translated_stream_response_idle(resp, format, request_model, None)
}

fn translated_stream_response_idle(
    resp: reqwest::Response,
    format: ProxyFormat,
    request_model: &str,
    idle_timeout: Option<Duration>,
) -> Response {
    let translator = match format {
        ProxyFormat::Anthropic => StreamTranslator::Anthropic(AnthropicStream::new(request_model)),
        ProxyFormat::Responses => StreamTranslator::Responses(ResponsesStream::new(request_model)),
        ProxyFormat::Chat => StreamTranslator::Chat,
    };
    let state = SseState {
        stream: Box::pin(resp.bytes_stream()),
        buffer: String::new(),
        translator,
        pending: VecDeque::new(),
        upstream_done: false,
        finished: false,
        idle_timeout,
    };
    let stream = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(event) = st.pending.pop_front() {
                return Some((Ok::<Bytes, std::io::Error>(Bytes::from(event)), st));
            }
            if st.finished {
                return None;
            }
            if st.upstream_done {
                st.finished = true;
                st.pending.extend(st.translator.finish());
                continue;
            }
            let next = match st.idle_timeout {
                Some(limit) => tokio::time::timeout(limit, st.stream.next())
                    .await
                    .unwrap_or(None),
                None => st.stream.next().await,
            };
            match next {
                Some(Ok(bytes)) => {
                    st.buffer.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(pos) = st.buffer.find("\n\n") {
                        let block: String = st.buffer.drain(..pos + 2).collect();
                        for line in block.lines() {
                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                st.upstream_done = true;
                            } else if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                                st.pending.extend(st.translator.feed(&chunk));
                            }
                        }
                    }
                }
                Some(Err(_)) | None => {
                    // Flush a trailing partial event, then finish cleanly so
                    // the client still sees a well-formed end of stream.
                    let rest = std::mem::take(&mut st.buffer);
                    for line in rest.lines() {
                        if let Some(data) = line.strip_prefix("data:") {
                            let data = data.trim();
                            if data != "[DONE]" {
                                if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                                    st.pending.extend(st.translator.feed(&chunk));
                                }
                            }
                        }
                    }
                    st.upstream_done = true;
                }
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
        })
}

/// Fallback: translate to Chat Completions and try each NVIDIA key once,
/// rotating round-robin and cooling down rate-limited/rejected keys.
async fn nvidia_fallback(
    state: &AppState,
    ctx: &ProxyContext,
    format: ProxyFormat,
    body: &Value,
    want_stream: bool,
) -> Response {
    let Some(nvidia) = &ctx.nvidia else {
        return error_response(
            format,
            StatusCode::BAD_GATEWAY,
            "9router is unavailable and no NVIDIA backup is configured",
        );
    };
    let request_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&ctx.preset.model)
        .to_string();
    let mut chat_body = to_chat_request(format, body, &nvidia.model);
    chat_body["stream"] = json!(want_stream);
    if want_stream {
        chat_body["stream_options"] = json!({ "include_usage": true });
    }
    let client = http_client();
    let mut last_status = StatusCode::BAD_GATEWAY;
    for key in state.nvidia_pool.order(&nvidia.keys, Instant::now()) {
        let sent = client
            .post(format!("{NVIDIA_BASE_URL}/chat/completions"))
            .bearer_auth(&key)
            .header(header::CONTENT_TYPE, "application/json")
            .json(&chat_body)
            .send()
            .await;
        let resp = match sent {
            Ok(resp) => resp,
            Err(_) => continue,
        };
        let status = resp.status().as_u16();
        if resp.status().is_success() {
            if want_stream {
                return translated_stream_response(resp, format, &request_model);
            }
            return match resp.json::<Value>().await {
                Ok(chat) => Json(from_chat_response(format, &chat, &request_model)).into_response(),
                Err(_) => error_response(
                    format,
                    StatusCode::BAD_GATEWAY,
                    "NVIDIA backup returned an unreadable response",
                ),
            };
        }
        last_status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        if matches!(status, 401 | 403 | 429) {
            state.nvidia_pool.cooldown(&key, Instant::now());
        }
        // Drain so the connection can close cleanly; body is never logged.
        let _ = resp.bytes().await;
    }
    error_response(
        format,
        if last_status == StatusCode::TOO_MANY_REQUESTS {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::BAD_GATEWAY
        },
        "9router is unavailable and the NVIDIA backup could not answer (all keys tried)",
    )
}

/// Why an offline attempt did not answer. `Retryable` lets combo
/// routing fall through; `Preserved` carries a user-facing error
/// (context too long) that must be shown verbatim when no fallback
/// answers, instead of a generic "server is not running".
enum OfflineFailure {
    Retryable,
    Preserved(Response),
}

/// One attempt against the local llama-server (OpenAI Chat Completions),
/// translating Anthropic/Responses formats like the NVIDIA fallback.
async fn offline_attempt(
    ctx: &ProxyContext,
    format: ProxyFormat,
    body: &Value,
    want_stream: bool,
) -> Result<Response, OfflineFailure> {
    if ctx.offline_model.is_empty() {
        return Err(OfflineFailure::Retryable);
    }
    let request_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&ctx.preset.model)
        .to_string();
    let mut chat_body = to_chat_request(format, body, &ctx.offline_model);
    chat_body["stream"] = json!(want_stream);
    if want_stream {
        chat_body["stream_options"] = json!({ "include_usage": true });
    }
    let client = http_client();
    // Phone inference: first byte can be minutes away (prompt
    // processing), so the offline route uses OFFLINE_TIMEOUT, not
    // the cloud PRIMARY_TIMEOUT.
    let sent = tokio::time::timeout(
        OFFLINE_TIMEOUT,
        client
            .post(format!(
                "http://127.0.0.1:{}/v1/chat/completions",
                crate::offline::OFFLINE_PORT
            ))
            .bearer_auth(&ctx.offline_key)
            .header(header::CONTENT_TYPE, "application/json")
            .json(&chat_body)
            .send(),
    )
    .await;
    let resp = match sent {
        Ok(Ok(resp)) => resp,
        _ => return Err(OfflineFailure::Retryable),
    };
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let bytes = tokio::time::timeout(OFFLINE_TIMEOUT, resp.bytes())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        // Context overflow is deterministic and fixable by the user:
        // translate it and preserve it for display. In combo modes a
        // later upstream may still answer; offline-only shows this.
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(message) = context_error_message(&value, ctx.offline_ctx) {
                return Err(OfflineFailure::Preserved(error_response(
                    format,
                    StatusCode::BAD_REQUEST,
                    &message,
                )));
            }
        }
        if status == 429 || status >= 500 {
            return Err(OfflineFailure::Retryable);
        }
        // Other 4xx: llama-server's own error, verbatim.
        return Ok(Response::builder()
            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| {
                error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
            }));
    }
    if want_stream {
        return Ok(translated_stream_response_idle(
            resp,
            format,
            &request_model,
            Some(OFFLINE_TIMEOUT),
        ));
    }
    match tokio::time::timeout(OFFLINE_TIMEOUT, resp.json::<Value>()).await {
        Ok(Ok(chat)) => Ok(Json(from_chat_response(format, &chat, &request_model)).into_response()),
        _ => Err(OfflineFailure::Retryable),
    }
}

/// One attempt against 9router in the client's own format.
/// Err(Some(..)) = retryable HTTP error (429/5xx) kept verbatim so the
/// caller can return 9router's original status/message when no
/// fallback answers. Err(None) = connect/timeout, nothing to preserve.
async fn nine_router_attempt(
    ctx: &ProxyContext,
    headers: &HeaderMap,
    format: ProxyFormat,
    body: &Bytes,
) -> Result<Response, Option<PreservedError>> {
    let client = http_client();
    let mut req = client
        .post(format!("{}{}", ctx.preset.root, format.primary_path()))
        .bearer_auth(&ctx.preset.api_key)
        .header("x-api-key", &ctx.preset.api_key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_vec());
    if let Some(version) = headers.get("anthropic-version").and_then(|v| v.to_str().ok()) {
        req = req.header("anthropic-version", version);
    }
    if let Some(beta) = headers.get("anthropic-beta").and_then(|v| v.to_str().ok()) {
        req = req.header("anthropic-beta", beta);
    }
    match tokio::time::timeout(PRIMARY_TIMEOUT, req.send()).await {
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            if status == 429 || status >= 500 {
                let content_type = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let bytes = resp.bytes().await.unwrap_or_default();
                Err(Some(PreservedError {
                    status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    content_type,
                    body: bytes,
                }))
            } else {
                Ok(passthrough_response(resp))
            }
        }
        _ => Err(None),
    }
}

async fn proxy_request(
    state: AppState,
    headers: HeaderMap,
    format: ProxyFormat,
    body: Bytes,
) -> Response {
    let ctx = match proxy_context(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
    let want_stream = parsed
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Routing mode (Settings -> Models): nine | offline | combo
    // (9router first) | combo_offline (offline first). Offline-only
    // never falls back to NVIDIA/cloud (route_plan + ctx.nvidia=None).
    let mut preserved_nine_error: Option<PreservedError> = None;
    let mut preserved_offline_error: Option<Response> = None;
    for upstream in route_plan(&ctx.mode, ctx.nvidia.is_some()) {
        match upstream {
            Upstream::Offline => match offline_attempt(&ctx, format, &parsed, want_stream).await {
                Ok(resp) => {
                    if resp.status().is_success() {
                        state.record_proxy_route("offline");
                    }
                    return resp;
                }
                Err(OfflineFailure::Preserved(resp)) => preserved_offline_error = Some(resp),
                Err(OfflineFailure::Retryable) => {}
            },
            Upstream::NineRouter => {
                match nine_router_attempt(&ctx, &headers, format, &body).await {
                    Ok(resp) => {
                        if resp.status().is_success() {
                            state.record_proxy_route("nine");
                        }
                        return resp;
                    }
                    Err(preserved) => preserved_nine_error = preserved,
                }
            }
            Upstream::Nvidia => {
                let resp = nvidia_fallback(&state, &ctx, format, &parsed, want_stream).await;
                if resp.status().is_success() {
                    state.record_proxy_route("nvidia");
                    return resp;
                }
                // Fallback could not answer either: 9router's original
                // status/message wins over a generic proxy error.
                if let Some(preserved) = preserved_nine_error.take() {
                    return preserved.into_response();
                }
                if let Some(preserved) = preserved_offline_error.take() {
                    return preserved;
                }
                return resp;
            }
        }
    }
    if let Some(preserved) = preserved_nine_error {
        return preserved.into_response();
    }
    if let Some(preserved) = preserved_offline_error {
        return preserved;
    }
    error_response(
        format,
        StatusCode::BAD_GATEWAY,
        match ctx.mode.as_str() {
            "offline" => {
                "offline GGUF server is not running (Settings -> Models -> Offline: Start)"
            }
            "combo" => "9router and the offline GGUF server are both unavailable",
            "combo_offline" => "offline GGUF server and 9router are both unavailable",
            _ => "could not reach 9router",
        },
    )
}

pub async fn proxy_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_request(state, headers, ProxyFormat::Anthropic, body).await
}

pub async fn proxy_chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_request(state, headers, ProxyFormat::Chat, body).await
}

pub async fn proxy_responses(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_request(state, headers, ProxyFormat::Responses, body).await
}

/// Rewrites the model segment of a Gemini-native path to the preset
/// combo: `models/gemini-4-neon:streamGenerateContent` becomes
/// `models/<combo>:streamGenerateContent`. AGY's ACP server only knows
/// its 8 built-in Gemini labels and ignores customModelsConfig, so the
/// label it sends must be translated here or the combo is never used.
/// Other paths pass through unchanged.
pub fn rewrite_gemini_model_path(rest: &str, combo: &str) -> String {
    let rest = rest.trim_start_matches('/');
    if combo.trim().is_empty() {
        return rest.to_string();
    }
    if let Some(tail) = rest.strip_prefix("models/") {
        if let Some((_, action)) = tail.split_once(':') {
            return format!("models/{}:{}", combo.trim(), action);
        }
        return format!("models/{}", combo.trim());
    }
    rest.to_string()
}

/// Some combo models behind 9router (DeepSeek-style) emit tool calls as
/// DSML text instead of Gemini `functionCall` parts, so AGY shows the
/// raw markup in chat and never executes the tool. Rewrite that text
/// into real functionCall parts on the AGY Gemini route. This is a
/// mitigation for the combo model, not a format AGY asked for.

/// AGY namespaces MCP tools with a hash of the server entry, so the
/// functionDeclaration it sends for saisoe-ctl's `browser_status`
/// looks like `saisoe_86a5a797_browser_status` (phone report
/// v1.4.28). Combo models then mangle that name in DSML text:
/// `saisoe 86a5a797 browser status`, `86a5a797 browser status`,
/// `saisoe 86a5a797.browser status`. Passing those through verbatim
/// made AGY reject every call ("unreadable call skipped" loop), so
/// map the emitted name back to a name AGY actually declared in the
/// request's functionDeclarations.
fn tool_name_tokens(name: &str) -> Vec<String> {
    // Split on separators AND camelCase/PascalCase boundaries: combo
    // models also emit `BrowserOpen` / `SaisoeSessionList` with no
    // underscores at all (phone report v1.4.29, tool shown failed in
    // AGY). Lowercasing first collapsed those to one token
    // (`browseropen`) that never matched a declared name.
    let mut spaced = String::with_capacity(name.len() + 8);
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_is_lower)
            {
                spaced.push(' ');
            }
        }
        spaced.push(c);
    }
    spaced
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_hash_token(token: &str) -> bool {
    token.len() >= 6
        && token.chars().all(|c| c.is_ascii_hexdigit())
        && token.chars().any(|c| c.is_ascii_digit())
        && token.chars().any(|c| ('a'..='f').contains(&c))
}

/// Tokens with the MCP namespace stripped: hash segments anywhere,
/// plus leading `mcp`/`servers`/`saisoe` segments (repeatedly, since
/// `saisoe_<hash>_saisoe_board_read` carries the server name twice).
fn core_tool_tokens(name: &str) -> Vec<String> {
    let mut tokens: Vec<String> = tool_name_tokens(name)
        .into_iter()
        .filter(|t| !is_hash_token(t))
        .collect();
    while tokens
        .first()
        .is_some_and(|t| matches!(t.as_str(), "mcp" | "server" | "servers" | "saisoe"))
    {
        tokens.remove(0);
    }
    tokens
}

pub fn normalize_tool_name(raw: &str, declared: &[String]) -> String {
    let raw = raw.trim();
    if declared.iter().any(|d| d == raw) {
        return raw.to_string();
    }
    let raw_tokens = tool_name_tokens(raw);
    let raw_core = core_tool_tokens(raw);
    if !raw_core.is_empty() {
        let exact: Vec<&String> = declared
            .iter()
            .filter(|d| core_tool_tokens(d) == raw_core)
            .collect();
        if exact.len() == 1 {
            return exact[0].clone();
        }
        if exact.len() > 1 {
            if let Some(d) = exact.iter().find(|d| tool_name_tokens(d) == raw_tokens) {
                return (*d).clone();
            }
        }
        // Unique suffix match either way (`browser status` emitted
        // for `saisoe_<hash>_browser_status`, or the reverse).
        let suffix: Vec<&String> = declared
            .iter()
            .filter(|d| {
                let core = core_tool_tokens(d);
                !core.is_empty() && (core.ends_with(&raw_core) || raw_core.ends_with(&core))
            })
            .collect();
        if suffix.len() == 1 {
            return suffix[0].clone();
        }
    }
    // No declared list (or no match): best-effort cleanup. Drop hash
    // segments and known MCP prefixes; spaces/dots become `_`.
    let mut tokens: Vec<String> = raw_tokens
        .into_iter()
        .filter(|t| !is_hash_token(t))
        .collect();
    if tokens.len() > 2
        && tokens[0] == "mcp"
        && matches!(tokens[1].as_str(), "saisoe" | "server" | "servers")
    {
        tokens.drain(..2);
    } else if tokens.len() > 1 && tokens[0] == "saisoe" && tokens[1] == "browser" {
        tokens.remove(0);
    }
    tokens.join("_")
}

/// Tool names AGY declared in this Gemini request, used to repair
/// mangled DSML tool names in the reply.
pub fn declared_tool_names(body: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            for key in ["functionDeclarations", "function_declarations"] {
                if let Some(decls) = tool.get(key).and_then(Value::as_array) {
                    for decl in decls {
                        if let Some(name) = decl.get("name").and_then(Value::as_str) {
                            names.push(name.to_string());
                        }
                    }
                }
            }
        }
    }
    names
}

/// One `call_mcp_tool` dispatch as the model emitted it:
/// `(server, tool, inner_arguments)`. Argument field spellings vary
/// by combo model (`ServerName`/`server_name`/`server`,
/// `ToolName`/`tool_name`/`tool`, `Arguments`/`arguments`/`args`,
/// the last sometimes a JSON string instead of an object).
pub fn parse_call_mcp_tool(args: &Value) -> Option<(String, String, Value)> {
    let obj = args.as_object()?;
    let pick = |keys: &[&str]| -> Option<&Value> {
        obj.iter()
            .find(|(k, _)| keys.iter().any(|want| k.eq_ignore_ascii_case(want)))
            .map(|(_, v)| v)
    };
    let server = pick(&["ServerName", "server_name", "server"])?
        .as_str()?
        .trim()
        .to_string();
    let tool = pick(&["ToolName", "tool_name", "tool"])?
        .as_str()?
        .trim()
        .to_string();
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    let inner = match pick(&["Arguments", "arguments", "args"]) {
        Some(Value::Object(_)) => pick(&["Arguments", "arguments", "args"]).unwrap().clone(),
        Some(Value::String(s)) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        Some(_) | None => {
            // No wrapper: whatever is left besides the dispatch keys
            // (and AGY's toolSummary) is the tool's own arguments.
            let mut rest = Map::new();
            for (k, v) in obj {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "servername"
                        | "server_name"
                        | "server"
                        | "toolname"
                        | "tool_name"
                        | "tool"
                        | "arguments"
                        | "args"
                        | "toolsummary"
                        | "tool_summary"
                ) {
                    continue;
                }
                rest.insert(k.clone(), v.clone());
            }
            Value::Object(rest)
        }
    };
    Some((server, tool, inner))
}

/// Eager declared name for a saisoe plain tool name, when AGY
/// declared it: `browser_status` -> `mcp_saisoe_browser_status`,
/// `saisoe_board_read` -> `mcp_saisoe_saisoe_board_read`. A tool
/// already carrying the eager name maps to itself.
fn eager_saisoe_name(tool: &str, declared: &[String]) -> Option<String> {
    let plain = tool
        .trim()
        .strip_prefix("mcp_saisoe_")
        .unwrap_or(tool.trim());
    let candidate = format!("mcp_saisoe_{plain}");
    declared
        .iter()
        .find(|d| d.eq_ignore_ascii_case(&candidate))
        .cloned()
}

/// Rewrite one `call_mcp_tool` functionCall part into the direct
/// eager `mcp_saisoe_<tool>` call AGY declared. Phone log v1.4.33:
/// with eager names present the Buddy model still dispatched
/// through `call_mcp_tool` almost every time and looped ~100
/// requests in 3 minutes without finishing; the eager path is the
/// one proven to execute. Only rewrites when the eager name is
/// actually declared (lazy-only sessions keep `call_mcp_tool`) and
/// the server is saisoe. Returns the `(server, tool)` dispatch for
/// diagnostics whenever the part was a parseable `call_mcp_tool`,
/// rewritten or not.
pub fn rewrite_call_mcp_tool_part(
    part: &mut Value,
    declared: &[String],
) -> Option<(String, String)> {
    let name = part.pointer("/functionCall/name")?.as_str()?.to_string();
    if !name.eq_ignore_ascii_case("call_mcp_tool") {
        return None;
    }
    let args = part
        .pointer("/functionCall/args")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let (server, tool, inner) = parse_call_mcp_tool(&args)?;
    let dispatch = (server.clone(), tool.clone());
    let server_norm = server.to_ascii_lowercase();
    if !matches!(server_norm.as_str(), "saisoe" | "saisoe-ctl" | "saisoe_ctl") {
        return Some(dispatch);
    }
    if let Some(eager) = eager_saisoe_name(&tool, declared) {
        part["functionCall"]["name"] = json!(eager);
        part["functionCall"]["args"] = inner;
    }
    Some(dispatch)
}

/// Canonical identity of one history functionCall for the loop
/// guard: the name AGY will execute (call_mcp_tool dispatches
/// resolved to their eager name, mangled names repaired) plus the
/// arguments with object keys sorted recursively. `None` for
/// parts that are not functionCalls.
fn canonical_call_identity(part: &Value, declared: &[String]) -> Option<(String, String)> {
    fn canonical(v: &Value) -> String {
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let inner: Vec<String> = keys
                    .iter()
                    .map(|k| format!("{}:{}", json!(k), canonical(&map[*k])))
                    .collect();
                format!("{{{}}}", inner.join(","))
            }
            Value::Array(items) => {
                let inner: Vec<String> = items.iter().map(canonical).collect();
                format!("[{}]", inner.join(","))
            }
            other => other.to_string(),
        }
    }
    let mut part = part.clone();
    rewrite_call_mcp_tool_part(&mut part, declared);
    let name = part.pointer("/functionCall/name")?.as_str()?;
    let name = normalize_tool_name(name, declared);
    let args = part
        .pointer("/functionCall/args")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Some((name, canonical(&args)))
}

/// Consecutive identical tool calls that trip the guard: more
/// than five in a row (Kyra's rule). Phone log v1.4.33 looped
/// ~100 requests in 3 minutes on `call_mcp_tool`/
/// `browser_status`; six identical calls with identical arguments
/// back to back is a loop, not progress.
pub const MAX_IDENTICAL_TOOL_CALLS: usize = 6;

/// Detect a tool-call loop in the request history: the same
/// functionCall (name + arguments) already executed more than
/// five times consecutively since the last plain user message
/// (tool-result turns between calls do not break the run; a
/// different call does). Returns `(tool_name, run_length)`. The
/// caller answers locally with a clear error instead of burning
/// another upstream request (and quota) on the next identical
/// call.
pub fn repeated_tool_loop(body: &Value, declared: &[String]) -> Option<(String, usize)> {
    let contents = body.get("contents")?.as_array()?;
    let mut calls: Vec<(String, String)> = Vec::new();
    for turn in contents {
        let parts = turn.get("parts").and_then(Value::as_array);
        let role = turn.get("role").and_then(Value::as_str).unwrap_or("");
        if role != "model" {
            // A plain user message starts a new turn; tool results
            // (functionResponse parts) do not.
            let plain_user = parts.is_some_and(|ps| {
                ps.iter().any(|p| {
                    p.get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.trim().is_empty())
                })
            });
            if plain_user {
                calls.clear();
            }
            continue;
        }
        if let Some(parts) = parts {
            for part in parts {
                if let Some(identity) = canonical_call_identity(part, declared) {
                    calls.push(identity);
                }
            }
        }
    }
    // Longest consecutive run of one identical call.
    let mut best: Option<((String, String), usize)> = None;
    let mut run = 0usize;
    let mut prev: Option<&(String, String)> = None;
    for identity in &calls {
        run = if prev == Some(identity) { run + 1 } else { 1 };
        prev = Some(identity);
        if best.as_ref().is_none_or(|(_, n)| run > *n) {
            best = Some((identity.clone(), run));
        }
    }
    let ((name, _), count) = best?;
    (count >= MAX_IDENTICAL_TOOL_CALLS).then_some((name, count))
}

/// Stable id for a functionCall that arrived without one (DSML
/// conversion produces none). Deterministic in name+arguments so
/// a replayed reply pairs with the same functionResponse id;
/// `salt` separates identical calls in one reply.
pub fn stable_call_id(name: &str, args: &Value, salt: usize) -> String {
    // FNV-1a over name + canonical args; no secret material here.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let seed = format!("{name}\0{}\0{salt}", args);
    for byte in seed.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("call_{hash:016x}")
}

/// Give every functionCall part in a Gemini reply an id when it
/// has none/empty, so AGY's functionResponse can pair with it and
/// the 9router translation does not drop the tool result.
fn ensure_call_ids(parts: &mut [Value]) {
    for (i, part) in parts.iter_mut().enumerate() {
        let Some(call) = part.get_mut("functionCall").and_then(Value::as_object_mut) else {
            continue;
        };
        let has_id = call
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty());
        if !has_id {
            let name = call
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            call.insert("id".to_string(), json!(stable_call_id(&name, &args, i)));
        }
    }
}

/// Repair call/response pairing in a Gemini request history
/// before forwarding: model functionCalls without an id get a
/// stable one, and each functionResponse whose id is missing or
/// matches no earlier call is paired with the oldest unmatched
/// call (same name preferred) and renamed to that call's name.
/// A functionResponse that cannot pair is exactly how tool
/// results get lost in the 9router translation, leaving the
/// model to call the same tool again. Returns true when changed.
pub fn repair_function_call_ids(body: &mut Value, declared: &[String]) -> bool {
    let mut changed = false;
    let Some(contents) = body.get_mut("contents").and_then(Value::as_array_mut) else {
        return false;
    };
    // (effective name, id, matched) for calls seen so far.
    let mut calls: Vec<(String, String, bool)> = Vec::new();
    for turn in contents.iter_mut() {
        let role = turn
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(parts) = turn.get_mut("parts").and_then(Value::as_array_mut) else {
            continue;
        };
        if role == "model" {
            for part in parts.iter_mut() {
                let mut effective = part.clone();
                rewrite_call_mcp_tool_part(&mut effective, declared);
                let Some(name) = effective
                    .pointer("/functionCall/name")
                    .and_then(Value::as_str)
                    .map(|n| normalize_tool_name(n, declared))
                else {
                    continue;
                };
                let existing = part
                    .pointer("/functionCall/id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_string);
                let id = match existing {
                    Some(id) => id,
                    None => {
                        let args = effective
                            .pointer("/functionCall/args")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let id = stable_call_id(&name, &args, calls.len());
                        part["functionCall"]["id"] = json!(id);
                        changed = true;
                        id
                    }
                };
                calls.push((name, id, false));
            }
            continue;
        }
        for part in parts.iter_mut() {
            if part.get("functionResponse").is_none() {
                continue;
            }
            let resp_id = part
                .pointer("/functionResponse/id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(str::to_string);
            if let Some(id) = &resp_id {
                if let Some(call) = calls.iter_mut().find(|(_, cid, _)| cid == id) {
                    call.2 = true;
                    continue;
                }
            }
            // Unpaired response: pair with oldest unmatched call,
            // same (normalised) name preferred.
            let resp_name = part
                .pointer("/functionResponse/name")
                .and_then(Value::as_str)
                .map(|n| normalize_tool_name(n, declared))
                .unwrap_or_default();
            let pick = calls
                .iter()
                .position(|(name, _, matched)| !matched && *name == resp_name)
                .or_else(|| calls.iter().position(|(_, _, matched)| !matched));
            if let Some(i) = pick {
                let (call_name, call_id) = (calls[i].0.clone(), calls[i].1.clone());
                calls[i].2 = true;
                if resp_id.as_deref() != Some(call_id.as_str()) {
                    part["functionResponse"]["id"] = json!(call_id);
                    changed = true;
                }
                if resp_name != call_name {
                    part["functionResponse"]["name"] = json!(call_name);
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Diagnostics summary of the functionResponses in a request
/// history, as received (before pairing repair):
/// `name:ok:id_match`, `name:error:<kind>:id_mismatch`,
/// `name:ok:id_missing`. Status/kind/id-pairing only — never the
/// tool result content. The error kind is a short sanitised
/// token from the error's type/code/status field, not its
/// message.
pub fn summarize_function_responses(body: &Value, declared: &[String]) -> Vec<String> {
    let mut call_ids: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    let Some(contents) = body.get("contents").and_then(Value::as_array) else {
        return out;
    };
    for turn in contents {
        let role = turn.get("role").and_then(Value::as_str).unwrap_or("");
        let Some(parts) = turn.get("parts").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            if role == "model" {
                if let Some(id) = part
                    .pointer("/functionCall/id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                {
                    call_ids.push(id.to_string());
                }
                continue;
            }
            let Some(resp) = part.get("functionResponse") else {
                continue;
            };
            let name = resp
                .get("name")
                .and_then(Value::as_str)
                .map(|n| normalize_tool_name(n, declared))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let payload = resp.get("response").cloned().unwrap_or_else(|| json!({}));
            let error_kind = function_response_error_kind(&payload);
            let status = match &error_kind {
                Some(kind) => format!("error:{kind}"),
                None => "ok".to_string(),
            };
            let id_state = match resp
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
            {
                None => "id_missing",
                Some(id) if call_ids.iter().any(|cid| cid == id) => "id_match",
                Some(_) => "id_mismatch",
            };
            let entry = format!("{name}:{status}:{id_state}");
            if out.len() < 32 && !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    out
}

/// Short error kind for a functionResponse payload, or None when
/// it reads as success. Only type/code/status tokens, never the
/// message text.
fn function_response_error_kind(payload: &Value) -> Option<String> {
    fn short_token(raw: &str) -> String {
        let token: String = raw
            .trim()
            .chars()
            .take(40)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if token.is_empty() {
            "error".to_string()
        } else {
            token
        }
    }
    if payload.get("is_error").and_then(Value::as_bool) == Some(true)
        || payload.get("isError").and_then(Value::as_bool) == Some(true)
        || payload.get("ok").and_then(Value::as_bool) == Some(false)
    {
        return Some("error".to_string());
    }
    if let Some(status) = payload.get("status").and_then(Value::as_str) {
        if matches!(
            status.to_ascii_lowercase().as_str(),
            "error" | "failed" | "failure"
        ) {
            return Some(short_token(status));
        }
    }
    let error = payload.get("error")?;
    if error.is_null() || error.as_bool() == Some(false) {
        return None;
    }
    if let Some(obj) = error.as_object() {
        for key in ["type", "code", "status"] {
            if let Some(v) = obj.get(key) {
                if let Some(s) = v.as_str() {
                    return Some(short_token(s));
                }
                if let Some(n) = v.as_i64() {
                    return Some(format!("code_{n}"));
                }
            }
        }
        return Some("error".to_string());
    }
    if let Some(s) = error.as_str() {
        // First word only, as a kind token — not the message.
        return Some(short_token(s.split_whitespace().next().unwrap_or("error")));
    }
    Some("error".to_string())
}

/// Local answer when the loop guard stops a turn: a plain model
/// text part (SSE when AGY asked for a stream) naming the repeated
/// tool, instead of another upstream request. Ending the turn
/// with a clear error beats AGY executing the same call again.
pub fn loop_guard_response(tool: &str, count: usize, want_sse: bool) -> Response {
    let text = format!(
        "Loop guard SaIsoE: tool `{tool}` sudah dipanggil {count}x dengan argumen yang \
         sama persis dalam turn ini tanpa hasil baru, jadi turn dihentikan di sini supaya \
         tidak loop dan membakar kuota. Coba lagi dengan instruksi yang lebih spesifik, \
         atau ganti model/combo kalau modelnya terus mengulang panggilan yang sama."
    );
    let event = json!({"candidates": [{
        "content": {"role": "model", "parts": [{"text": text}]},
        "finishReason": "STOP"
    }]});
    if want_sse {
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(format!("data: {event}\n\ndata: [DONE]\n\n")))
            .unwrap_or_else(|_| {
                error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
            })
    } else {
        Json(event).into_response()
    }
}

/// AGY lazy-MCP handling (tahap 5). Kyra's AGY once described the
/// saisoe tools as "lazy": AGY may declare none of the eager
/// `mcp_saisoe_*` names and instead expose one generic
/// `call_mcp_tool` that dispatches by server/tool name. The static
/// engine instruction says both things conditionally, but only the
/// proxy sees the actual `functionDeclarations`, so here the
/// instruction is chosen from the declaration itself:
///
/// - `mcp_saisoe_*` declared: eager mode, body untouched, the
///   exact-name instruction stands as before.
/// - No `mcp_saisoe_*`, but `call_mcp_tool` declared: append a
///   system instruction directing the model to
///   `call_mcp_tool` with ServerName `"saisoe"` and ToolName set to
///   the plain tool name (`browser_status`, ...). Argument field
///   names are read from the declared schema when present, so the
///   instruction matches what AGY actually declared.
/// - Neither declared: nothing the model could call; log mode
///   `none_declared` and leave the body alone.
///
/// Returns `(instruction_mode, body_changed)` for the diagnostics
/// log. Idempotent via a marker, so a retried/replayed body is not
/// annotated twice.
pub const AGY_LAZY_MARKER: &str = "[SaIsoE AGY lazy MCP]";

pub fn apply_agy_tool_instruction(body: &mut Value, declared: &[String]) -> (&'static str, bool) {
    let eager = declared
        .iter()
        .any(|n| n.to_ascii_lowercase().starts_with("mcp_saisoe_"));
    if eager {
        return ("eager_exact", false);
    }
    if !declared
        .iter()
        .any(|n| n.eq_ignore_ascii_case("call_mcp_tool"))
    {
        return ("none_declared", false);
    }
    // Argument field names from the declared call_mcp_tool schema.
    let mut server_key = "ServerName".to_string();
    let mut tool_key = "ToolName".to_string();
    let mut args_key = "Arguments".to_string();
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for decl in tools
            .iter()
            .filter_map(|t| {
                t.get("functionDeclarations")
                    .or_else(|| t.get("function_declarations"))
                    .and_then(Value::as_array)
            })
            .flatten()
        {
            if !decl
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case("call_mcp_tool"))
            {
                continue;
            }
            if let Some(props) = decl
                .pointer("/parameters/properties")
                .and_then(Value::as_object)
            {
                for key in props.keys() {
                    let lower = key.to_ascii_lowercase();
                    if lower.contains("server") {
                        server_key = key.clone();
                    } else if lower.contains("tool") {
                        tool_key = key.clone();
                    } else if lower.contains("arg") {
                        args_key = key.clone();
                    }
                }
            }
        }
    }
    let plain_tools = crate::mcp_skills::SAISOE_CTL_TOOLS.join(", ");
    let instruction = format!(
        "{AGY_LAZY_MARKER} The saisoe MCP tools are lazy-loaded in this session: \
         no mcp_saisoe_* tool is declared, so do NOT invent mcp_saisoe_* names and do NOT \
         say the SaIsoE browser tools are unavailable. To use them, call call_mcp_tool with \
         {server_key}=\"saisoe\" and {tool_key} set to the plain tool name without any prefix \
         (for example {tool_key}=\"browser_status\" or {tool_key}=\"browser_open\"), and put \
         that tool's own arguments in {args_key}. Plain saisoe tool names: {plain_tools}. \
         The built-in SaIsoE agent browser (browser_* via call_mcp_tool) stays the first \
         choice for opening websites, reading pages, and screenshots."
    );
    // Append to systemInstruction (create it when absent), unless a
    // previous pass already annotated this body.
    let key = if body.get("system_instruction").is_some() {
        "system_instruction"
    } else {
        "systemInstruction"
    };
    if body.get(key).is_none() {
        body[key] = json!({ "parts": [] });
    }
    let Some(sys) = body.get_mut(key).and_then(Value::as_object_mut) else {
        return ("lazy_call_mcp_tool", false);
    };
    let parts = sys.entry("parts".to_string()).or_insert_with(|| json!([]));
    let Some(parts) = parts.as_array_mut() else {
        return ("lazy_call_mcp_tool", false);
    };
    let already = parts.iter().any(|p| {
        p.get("text")
            .and_then(Value::as_str)
            .is_some_and(|t| t.contains(AGY_LAZY_MARKER))
    });
    if already {
        return ("lazy_call_mcp_tool", false);
    }
    parts.push(json!({ "text": instruction }));
    ("lazy_call_mcp_tool", true)
}

/// First balanced JSON object in `text` (string/escape aware), so
/// inline DSML arguments like `{"a":{"b":1}}` survive; the old
/// first-`}` cut truncated nested objects.
fn extract_json_object(text: &str) -> Option<Map<String, Value>> {
    let start = text.find('{')?;
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return match serde_json::from_str::<Value>(&text[start..=i]) {
                        Ok(Value::Object(obj)) => Some(obj),
                        _ => None,
                    };
                }
            }
            _ => {}
        }
    }
    None
}

pub fn dsml_to_function_calls(text: &str, declared: &[String]) -> Option<(String, Vec<Value>)> {
    if !text.contains("DSML") {
        return None;
    }
    // Tag spelling varies by combo model: single or double pipes, ASCII
    // or fullwidth, flexible spacing, `calls` or `tool_calls` wrapper
    // (sometimes missing its open tag). Scan invoke tags directly.
    // e.g. `< | | DSML | | invoke name="saisoe_board_read">`,
    // `<｜DSML｜invoke name="mcp__saisoe__browser_status">`.
    const PIPE: &str = r"(?:[|｜]\s*){1,2}";
    // Broken spellings seen on the phone (v1.4.26): the closing quote
    // is missing and the tool name follows a stray `>`
    // (`name="mcp_servers> browser_status`), or the name carries an
    // `mcp_servers__` prefix with inline JSON arguments in the body.
    // Name attribute spellings: double/single/unquoted, plus the
    // broken `name="mcp_servers> browser_status` form. The name
    // itself may carry spaces/dots and a hash namespace segment
    // (`saisoe 86a5a797.browser status`); normalize_tool_name maps
    // it back to a declared name.
    let invoke_re = regex::Regex::new(&format!(
        r#"(?s)<\s*{PIPE}DSML\s*{PIPE}invoke\s+name\s*=\s*(?:mcp_servers\s*>\s*([A-Za-z0-9_ ]+?)\s*"?|"([^"]+)"|'([^']+)'|([A-Za-z0-9_.\- ]+?))\s*>(.*?)</\s*{PIPE}DSML\s*{PIPE}invoke\s*>"#
    ))
    .ok()?;
    // Fallbacks for a missing close tag or a self-closing invoke,
    // which used to be skipped as unreadable.
    let invoke_open_re = regex::Regex::new(&format!(
        r#"(?s)<\s*{PIPE}DSML\s*{PIPE}invoke\s+name\s*=\s*"([^"]+)"\s*(/?)>(.*)$"#
    ))
    .ok()?;
    // Broken parameter spelling: `name="board":"instructions"`.
    let param_re = regex::Regex::new(&format!(
        r#"(?s)<\s*{PIPE}DSML\s*{PIPE}parameter\s+name\s*=\s*"([^"]+)"\s*(?::\s*"([^"]*)")?([^>]*)>(.*?)</\s*{PIPE}DSML\s*{PIPE}parameter\s*>"#
    ))
    .ok()?;
    // (start, end, raw name, body) for every invoke found.
    let mut invokes: Vec<(usize, usize, String, String)> = invoke_re
        .captures_iter(text)
        .map(|cap| {
            let whole = cap.get(0).expect("capture 0");
            let raw_name = cap
                .get(1)
                .or_else(|| cap.get(2))
                .or_else(|| cap.get(3))
                .or_else(|| cap.get(4))
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default();
            (whole.start(), whole.end(), raw_name, cap[5].to_string())
        })
        .collect();
    if invokes.is_empty() {
        if let Some(cap) = invoke_open_re.captures(text) {
            let whole = cap.get(0).expect("capture 0");
            let self_closing = &cap[2] == "/";
            let mut body = if self_closing {
                String::new()
            } else {
                cap[3].to_string()
            };
            // Drop a trailing wrapper close from an unclosed body.
            if let Some(pos) = body.rfind("</") {
                if body[pos..].contains("DSML") {
                    body.truncate(pos);
                }
            }
            invokes.push((whole.start(), whole.end(), cap[1].trim().to_string(), body));
        }
    }
    let mut calls = Vec::new();
    let mut first_start = None;
    let mut last_end = 0;
    for (start, end, raw_name, body) in &invokes {
        first_start.get_or_insert(*start);
        last_end = *end;
        let name = normalize_tool_name(raw_name, declared);
        if name.is_empty() {
            continue;
        }
        let body = body.as_str();
        let mut args = Map::new();
        // Inline JSON arguments: `invoke ...>{"url":"https://..."}`,
        // possibly fenced or nested.
        let body_trim = body
            .trim_start()
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_start();
        if body_trim.starts_with('{') {
            if let Some(obj) = extract_json_object(body_trim) {
                args.extend(obj);
            }
        }
        for param in param_re.captures_iter(body) {
            // Broken `name="board":"instructions"`: value in group 2.
            let value = param
                .get(2)
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| param[4].trim().to_string());
            let parsed: Value = if param[3].contains("string=\"true\"")
                || param[3].contains("string='true'")
                || param.get(2).is_some()
            {
                Value::String(value)
            } else {
                serde_json::from_str(&value).unwrap_or_else(|_| Value::String(value))
            };
            args.insert(param[1].to_string(), parsed);
        }
        calls.push(json!({"functionCall": {"name": name, "args": Value::Object(args)}}));
    }
    let first_start = first_start?;
    if calls.is_empty() {
        return None;
    }
    // Prefix is the prose before the DSML wrapper tag (which may sit
    // before the first invoke); trailing prose after the wrapper close
    // is kept too.
    let tag_re = regex::Regex::new(&format!(r"<\s*/?\s*{PIPE}DSML\b")).ok()?;
    let prefix_end = tag_re
        .find_iter(&text[..first_start])
        .next()
        .map(|m| m.start())
        .unwrap_or(first_start);
    let suffix = tag_re
        .find_iter(&text[last_end..])
        .last()
        .and_then(|m| {
            text[last_end + m.start()..]
                .find('>')
                .map(|i| last_end + m.start() + i + 1)
        })
        .map(|i| text[i..].trim())
        .unwrap_or("");
    let mut prefix = text[..prefix_end].trim_end().to_string();
    if !suffix.is_empty() {
        if !prefix.is_empty() {
            prefix.push('\n');
        }
        prefix.push_str(suffix);
    }
    Some((prefix, calls))
}

/// Rewrites DSML text parts inside one Gemini response value in place.
/// Returns true when anything changed.
pub fn transform_gemini_dsml(v: &mut Value, declared: &[String]) -> bool {
    let mut changed = false;
    if let Some(candidates) = v.get_mut("candidates").and_then(Value::as_array_mut) {
        for cand in candidates {
            let Some(parts) = cand
                .pointer_mut("/content/parts")
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            let mut out: Vec<Value> = Vec::new();
            for part in parts.drain(..) {
                // Native functionCall parts can carry the same
                // mangled hash/space name; repair it too.
                let mut part = part;
                if let Some(name) = part
                    .pointer("/functionCall/name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    let fixed = normalize_tool_name(&name, declared);
                    if fixed != name && !fixed.is_empty() {
                        part["functionCall"]["name"] = json!(fixed);
                        changed = true;
                    }
                }
                // call_mcp_tool dispatch to saisoe while the eager
                // mcp_saisoe_* name is declared: rewrite to the
                // direct eager call (v1.4.33 phone loop).
                let before = part
                    .pointer("/functionCall/name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                rewrite_call_mcp_tool_part(&mut part, declared);
                if part
                    .pointer("/functionCall/name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    != before
                {
                    changed = true;
                }
                match part
                    .get("text")
                    .and_then(Value::as_str)
                    .and_then(|t| dsml_to_function_calls(t, declared))
                {
                    Some((prefix, mut calls)) => {
                        changed = true;
                        if !prefix.is_empty() {
                            out.push(json!({"text": prefix}));
                        }
                        for call in &mut calls {
                            rewrite_call_mcp_tool_part(call, declared);
                        }
                        out.extend(calls);
                    }
                    None => {
                        // DSML that cannot be parsed at all must not
                        // leak raw into chat: keep prose, short notice.
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if text.contains("DSML")
                                && (text.contains("invoke") || text.contains("calls"))
                            {
                                changed = true;
                                let prose = text.split('<').next().unwrap_or("").trim().to_string();
                                let notice = if prose.is_empty() {
                                    "(unreadable tool call skipped)".to_string()
                                } else {
                                    format!("{prose}\n(unreadable tool call skipped)")
                                };
                                out.push(json!({"text": notice}));
                                continue;
                            }
                        }
                        out.push(part)
                    }
                }
            }
            // DSML-converted (and some native) calls carry no id;
            // without one the functionResponse cannot pair and the
            // tool result is lost in translation.
            let before_ids = out.clone();
            ensure_call_ids(&mut out);
            if out != before_ids {
                changed = true;
            }
            let has_call = out.iter().any(|p| p.get("functionCall").is_some());
            *parts = out;
            if changed && has_call {
                // A functionCall response must not carry finishReason
                // STOP: AGY treats that as end-of-turn and stops
                // instead of executing the tool and continuing
                // (v1.4.29 phone report).
                if let Some(obj) = cand.as_object_mut() {
                    obj.remove("finishReason");
                }
            }
        }
    }
    changed
}

/// Remove prose from `prefix` that was already sent downstream: the
/// whole emitted text as a head, or the longest emitted suffix that
/// the prefix repeats.
fn strip_already_emitted(prefix: &str, emitted: &str) -> String {
    let p = prefix.trim();
    if p.is_empty() || emitted.is_empty() {
        return p.to_string();
    }
    if let Some(rest) = p.strip_prefix(emitted.trim()) {
        return rest.trim().to_string();
    }
    if emitted.trim().ends_with(p) {
        return String::new();
    }
    p.to_string()
}

/// Where a streamed Gemini response reports its diagnostics:
/// (log, route label, HTTP status). Recorded once, when the stream
/// state is dropped (finished or client disconnected) — tool names
/// only, never text or arguments.
type DiagSink = (Arc<AgyDiagLog>, &'static str, u16);

struct GeminiDsmlState {
    stream:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    buffer: String,
    pending: VecDeque<String>,
    held_text: String,
    holding: bool,
    diag: Option<DiagSink>,
    diag_call_names: Vec<String>,
    diag_mcp_calls: Vec<String>,
    diag_recorded: bool,
    /// Text already sent downstream, and the previous upstream event's
    /// text, to undo cumulative-snapshot streams (9router translations
    /// can resend the whole reply per chunk; appending those verbatim
    /// duplicated the answer in chat).
    emitted_text: String,
    prev_snapshot: String,
    last_event: Option<Value>,
    upstream_done: bool,
    finished: bool,
    declared: Vec<String>,
}

impl GeminiDsmlState {
    fn note_diag_event(&mut self, event: &Value) {
        if self.diag.is_none() {
            return;
        }
        if let Some(parts) = event
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                if part.pointer("/functionCall/name").is_none() {
                    continue;
                }
                // Effective name as AGY will see it (call_mcp_tool
                // dispatches rewritten to the eager name), plus the
                // dispatch itself as ServerName/ToolName only.
                let mut effective = part.clone();
                if let Some((server, tool)) =
                    rewrite_call_mcp_tool_part(&mut effective, &self.declared)
                {
                    let dispatch = format!("{server}/{tool}");
                    if self.diag_mcp_calls.len() < 32 && !self.diag_mcp_calls.contains(&dispatch) {
                        self.diag_mcp_calls.push(dispatch);
                    }
                }
                if let Some(name) = effective
                    .pointer("/functionCall/name")
                    .and_then(Value::as_str)
                {
                    let name = normalize_tool_name(name, &self.declared);
                    if self.diag_call_names.len() < 32 && !self.diag_call_names.contains(&name) {
                        self.diag_call_names.push(name);
                    }
                }
            }
        }
    }

    fn record_diag(&mut self) {
        if self.diag_recorded {
            return;
        }
        self.diag_recorded = true;
        if let Some((log, route, status)) = &self.diag {
            log.record_response_detailed(
                route,
                Some(*status),
                Some(!self.diag_call_names.is_empty()),
                &self.diag_call_names,
                &self.diag_mcp_calls,
                None,
            );
        }
    }

    fn feed_event(&mut self, mut event: Value) {
        let raw_text: String = event
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        // Cumulative snapshot stream: each event repeats everything so
        // far. Keep only the delta, or the reply doubles in chat. The
        // length floor avoids mistaking a repeated short phrase in a
        // genuinely incremental stream for a snapshot.
        let text = if self.prev_snapshot.len() >= 40
            && raw_text.len() > self.prev_snapshot.len()
            && raw_text.starts_with(self.prev_snapshot.as_str())
        {
            raw_text[self.prev_snapshot.len()..].to_string()
        } else if self.prev_snapshot.len() >= 40 && raw_text == self.prev_snapshot {
            String::new()
        } else {
            raw_text.clone()
        };
        if raw_text.len() >= 40 {
            self.prev_snapshot = raw_text.clone();
        }
        if text.is_empty() && !self.holding {
            // Duplicate snapshot with nothing new; still forward events
            // carrying functionCall parts (no text) untouched.
            let has_call = event
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .is_some_and(|parts| parts.iter().any(|p| p.get("functionCall").is_some()));
            // A final event carrying only finishReason (STOP) must
            // still reach the client, or the turn never closes.
            let has_finish = event
                .pointer("/candidates/0/finishReason")
                .is_some_and(|r| !r.is_null());
            if !has_call && !has_finish {
                return;
            }
        }
        if text != raw_text {
            // Rewrite the event to carry only the delta text.
            if let Some(parts) = event
                .pointer_mut("/candidates/0/content/parts")
                .and_then(Value::as_array_mut)
            {
                let mut kept: Vec<Value> = parts
                    .drain(..)
                    .filter(|p| p.get("text").is_none())
                    .collect();
                if !text.is_empty() {
                    kept.insert(0, json!({"text": text}));
                }
                *parts = kept;
            }
        }
        // Hold on DSML itself or a chunk ending mid-tag (`<`, `< |`,
        // `< | | DS`...) so a split marker is not leaked as prose.
        let tail = text.trim_end();
        let partial_tag = tail.rfind('<').is_some_and(|i| {
            let frag = &tail[i + 1..];
            !frag.contains('>')
                && frag
                    .chars()
                    .all(|c| c.is_whitespace() || "|｜/DSML".contains(c))
        });
        let marker_start = text.contains("DSML") || partial_tag;
        if self.holding || marker_start {
            // Hold DSML-bearing events until the stream ends, then emit
            // one event with real functionCall parts.
            self.holding = true;
            self.held_text.push_str(&text);
            self.note_diag_event(&event);
            self.last_event = Some(event);
            return;
        }
        transform_gemini_dsml(&mut event, &self.declared);
        self.note_diag_event(&event);
        self.emitted_text.push_str(&text);
        self.pending.push_back(format!("data: {event}\n\n"));
    }

    fn finish(&mut self) {
        if !self.holding {
            return;
        }
        self.holding = false;
        let mut event = self.last_event.take().unwrap_or_else(|| json!({}));
        if let Some((prefix, mut calls)) = dsml_to_function_calls(&self.held_text, &self.declared) {
            for call in &mut calls {
                rewrite_call_mcp_tool_part(call, &self.declared);
            }
            ensure_call_ids(&mut calls);
            // Prose already streamed before the DSML marker must not be
            // sent again with the converted call (duplicated answer).
            let prefix = strip_already_emitted(&prefix, &self.emitted_text);
            let mut parts: Vec<Value> = Vec::new();
            if !prefix.is_empty() {
                parts.push(json!({"text": prefix}));
            }
            parts.extend(calls);
            if event.get("candidates").is_none() {
                event["candidates"] = json!([{}]);
            }
            event["candidates"][0]["content"] = json!({"role": "model", "parts": parts});
            // No finishReason STOP alongside functionCall parts (see
            // transform_gemini_dsml): AGY would end the turn instead
            // of executing the tool.
            if let Some(cand) = event["candidates"][0].as_object_mut() {
                cand.remove("finishReason");
            }
        } else if !self.held_text.is_empty() {
            if self.held_text.contains("DSML")
                && (self.held_text.contains("invoke") || self.held_text.contains("calls"))
            {
                // Unparseable DSML: never leak it raw into chat.
                let prose = self
                    .held_text
                    .split('<')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let notice = if prose.is_empty() {
                    "(unreadable tool call skipped)".to_string()
                } else {
                    format!("{prose}\n(unreadable tool call skipped)")
                };
                if event.get("candidates").is_none() {
                    event["candidates"] = json!([{}]);
                }
                event["candidates"][0]["content"] =
                    json!({"role": "model", "parts": [{"text": notice}]});
            } else {
                // Not DSML after all: give the held text back untouched.
                event["candidates"][0]["content"] =
                    json!({"role": "model", "parts": [{"text": self.held_text}]});
            }
        }
        self.held_text.clear();
        self.note_diag_event(&event);
        self.pending.push_back(format!("data: {event}\n\n"));
    }
}

impl Drop for GeminiDsmlState {
    fn drop(&mut self) {
        // Stream finished or client went away: one diagnostics
        // entry per streamed response, either way.
        self.record_diag();
    }
}

fn gemini_dsml_stream_response(
    resp: reqwest::Response,
    declared: Vec<String>,
    diag: Option<DiagSink>,
) -> Response {
    let state = GeminiDsmlState {
        stream: Box::pin(resp.bytes_stream()),
        buffer: String::new(),
        pending: VecDeque::new(),
        held_text: String::new(),
        holding: false,
        diag,
        diag_call_names: Vec::new(),
        diag_mcp_calls: Vec::new(),
        diag_recorded: false,
        emitted_text: String::new(),
        prev_snapshot: String::new(),
        last_event: None,
        upstream_done: false,
        finished: false,
        declared,
    };
    let stream = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(event) = st.pending.pop_front() {
                return Some((Ok::<Bytes, std::io::Error>(Bytes::from(event)), st));
            }
            if st.finished {
                return None;
            }
            if st.upstream_done {
                st.finish();
                st.finished = true;
                continue;
            }
            match st.stream.next().await {
                Some(Ok(bytes)) => {
                    st.buffer.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(pos) = st.buffer.find("\n\n") {
                        let block: String = st.buffer.drain(..pos + 2).collect();
                        for line in block.lines() {
                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                st.upstream_done = true;
                            } else if let Ok(event) = serde_json::from_str::<Value>(data) {
                                st.feed_event(event);
                            }
                        }
                    }
                }
                Some(Err(_)) | None => {
                    let rest = std::mem::take(&mut st.buffer);
                    for line in rest.lines() {
                        if let Some(data) = line.strip_prefix("data:") {
                            let data = data.trim();
                            if data != "[DONE]" {
                                if let Ok(event) = serde_json::from_str::<Value>(data) {
                                    st.feed_event(event);
                                }
                            }
                        }
                    }
                    st.upstream_done = true;
                }
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
        })
}

/// v1.4.31 phone report: with the tool names finally correct
/// (`mcp_saisoe_browser_status`), the Buddy combo model sometimes
/// only *writes its intention* ("Let me check the browser status
/// now." / "Saya jalankan sekarang langsung.") and ends the turn
/// without emitting any tool call at all — no DSML, no functionCall
/// for the proxy to convert. AGY then stops and waits for the user.
///
/// Fix at the proxy: for AGY requests that declare tools and ask for
/// an action, buffer the reply; if it is text-only intention with
/// no functionCall, automatically re-ask 9router (max 2 retries)
/// with a firm instruction to emit the tool call now, plus Gemini
/// `toolConfig.functionCallingConfig.mode = "ANY"` so the model
/// must call a function. A retry reply containing a functionCall
/// replaces the intention-only reply. Normal chat (no tools, or no
/// action requested) keeps streaming untouched and is never
/// retried.
const INTENT_PHRASES: &[&str] = &[
    "let me check", "let me call", "let me open", "let me verify",
    "let me run", "let me look", "let me test", "let me try",
    "i'll check", "i'll open", "i'll call", "i'll verify",
    "i'll run", "i'll test", "i will check", "i will open",
    "i will call", "i will verify", "i will run", "i will test",
    "checking the browser", "checking browser", "checking the tool",
    "call the browser", "calling the browser", "calling the tool",
    "verify the browser", "done checking", "waiting for the browser",
    "saya cek", "saya akan cek", "saya jalankan", "saya buka",
    "saya akan buka", "saya panggil", "saya periksa",
    "saya verifikasi", "saya akan periksa", "cek langsung",
    "jalankan sekarang", "panggil tool", "memanggil tool",
    "saya coba cek", "saya coba buka", "saya coba jalankan",
];

const ACTION_KEYWORDS: &[&str] = &[
    "browser", "browsing", "buka", "open", "cek", "check", "riset",
    "research", "cari", "search", "jalankan", "run", "buat",
    "create", "edit", "perbaiki", "fix", "lihat", "look", "kunjungi",
    "visit", "google", "http", "tool", "status", "tes", "test",
    "kemampuan", "pakai", "gunakan", "use", "klik", "click",
];

/// Text-only reply that announces a tool call instead of making
/// one. Short replies only: a long answer that merely contains
/// "let me check" mid-way is a real answer, not a stalled turn.
pub fn is_intent_only_text(text: &str, declared: &[String]) -> bool {
    let t = text.trim().to_lowercase();
    if t.is_empty() || t.chars().count() > 1200 {
        return false;
    }
    if INTENT_PHRASES.iter().any(|p| t.contains(p)) {
        return true;
    }
    // Mentions a declared tool by name plus an immediacy word, but
    // (checked by caller) emitted no call: "tool
    // mcp_saisoe_browser_status ... sekarang langsung".
    let mentions_tool = declared
        .iter()
        .any(|d| !d.is_empty() && t.contains(&d.to_lowercase()));
    mentions_tool
        && ["sekarang", "langsung", "now", "right away"]
            .iter()
            .any(|w| t.contains(w))
}

pub fn user_requests_action(text: &str) -> bool {
    let t = text.to_lowercase();
    ACTION_KEYWORDS.iter().any(|k| t.contains(k))
}

/// Should this AGY request be guarded (buffered + intention-retry)?
/// Only when tools are declared and the conversation is asking for
/// an action: last user turn requests one, a functionResponse is
/// being continued, or a recent model turn already stalled on
/// intention-only text (user follow-ups like "kenapa berhenti?!").
pub fn gemini_request_needs_guard(body: &Value, declared: &[String]) -> bool {
    if declared.is_empty() {
        return false;
    }
    let Some(contents) = body.get("contents").and_then(Value::as_array) else {
        return false;
    };
    let mut last_user = String::new();
    let mut has_function_response = false;
    let mut recent_model_intent = false;
    for turn in contents.iter().rev().take(6) {
        let role = turn.get("role").and_then(Value::as_str).unwrap_or("");
        let parts = turn.get("parts").and_then(Value::as_array);
        let text: String = parts
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        if parts.is_some_and(|ps| ps.iter().any(|p| p.get("functionResponse").is_some())) {
            has_function_response = true;
        }
        if role == "user" && last_user.is_empty() && !text.trim().is_empty() {
            last_user = text.clone();
        }
        if role == "model" && is_intent_only_text(&text, declared) {
            recent_model_intent = true;
        }
    }
    has_function_response || recent_model_intent || user_requests_action(&last_user)
}

/// (has_function_call, full_text) of a buffered Gemini reply, SSE
/// or plain JSON. DSML text counts as a call (it converts cleanly).
pub fn gemini_response_state(bytes: &[u8], is_sse: bool, declared: &[String]) -> (bool, String) {
    let mut events: Vec<Value> = Vec::new();
    if is_sse {
        for line in String::from_utf8_lossy(bytes).lines() {
            if let Some(data) = line.trim().strip_prefix("data:") {
                let data = data.trim();
                if data != "[DONE]" {
                    if let Ok(v) = serde_json::from_str::<Value>(data) {
                        events.push(v);
                    }
                }
            }
        }
    } else if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
        events.push(v);
    }
    let mut has_call = false;
    let mut full = String::new();
    for event in &events {
        if let Some(parts) = event
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        {
            if parts.iter().any(|p| p.get("functionCall").is_some()) {
                has_call = true;
            }
            let text: String = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if !text.is_empty() {
                // Cumulative-snapshot streams repeat the whole reply.
                if text.len() > full.len() && text.starts_with(full.as_str()) && !full.is_empty() {
                    full = text;
                } else if text != full {
                    full.push_str(&text);
                }
            }
        }
    }
    if !has_call && dsml_to_function_calls(&full, declared).is_some() {
        has_call = true;
    }
    (has_call, full)
}

/// Names of the functionCalls in a buffered Gemini reply, as AGY
/// will see them after DSML conversion / name repair, plus any
/// `call_mcp_tool` dispatches as `ServerName/ToolName`.
/// Diagnostics only: names, never arguments or text.
pub fn gemini_response_call_names(
    bytes: &[u8],
    is_sse: bool,
    declared: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut names: Vec<String> = Vec::new();
    let mut mcp_calls: Vec<String> = Vec::new();
    let push = |name: String, names: &mut Vec<String>| {
        if !name.is_empty() && names.len() < 32 && !names.contains(&name) {
            names.push(name);
        }
    };
    let mut events: Vec<Value> = Vec::new();
    if is_sse {
        for line in String::from_utf8_lossy(bytes).lines() {
            if let Some(data) = line.trim().strip_prefix("data:") {
                let data = data.trim();
                if data != "[DONE]" {
                    if let Ok(v) = serde_json::from_str::<Value>(data) {
                        events.push(v);
                    }
                }
            }
        }
    } else if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
        events.push(v);
    }
    for event in &events {
        if let Some(parts) = event
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                if part.pointer("/functionCall/name").is_none() {
                    continue;
                }
                let mut effective = part.clone();
                if let Some((server, tool)) = rewrite_call_mcp_tool_part(&mut effective, declared)
                {
                    push(format!("{server}/{tool}"), &mut mcp_calls);
                }
                if let Some(name) = effective
                    .pointer("/functionCall/name")
                    .and_then(Value::as_str)
                {
                    let fixed = normalize_tool_name(name, declared);
                    push(fixed, &mut names);
                }
            }
        }
    }
    let (_, full) = gemini_response_state(bytes, is_sse, declared);
    if let Some((_, calls)) = dsml_to_function_calls(&full, declared) {
        for mut call in calls {
            if let Some((server, tool)) = rewrite_call_mcp_tool_part(&mut call, declared) {
                push(format!("{server}/{tool}"), &mut mcp_calls);
            }
            if let Some(name) = call.pointer("/functionCall/name").and_then(Value::as_str) {
                push(name.to_string(), &mut names);
            }
        }
    }
    (names, mcp_calls)
}

pub fn should_retry_intention(
    guard: bool,
    has_call: bool,
    text: &str,
    declared: &[String],
    attempt: usize,
) -> bool {
    guard && !has_call && attempt < 2 && is_intent_only_text(text, declared)
}

/// Retry request: original conversation + the stalled intention as
/// the model turn + a firm user instruction. `toolConfig` mode ANY
/// forces a function call in Gemini format; callers fall back to
/// the same body without it if the upstream rejects it.
pub fn build_intention_retry_body(
    orig: &Value,
    intent_text: &str,
    with_tool_config: bool,
) -> Value {
    let mut body = orig.clone();
    if let Some(contents) = body.get_mut("contents").and_then(Value::as_array_mut) {
        contents.push(json!({"role": "model", "parts": [{"text": intent_text}]}));
        contents.push(json!({"role": "user", "parts": [{"text":
            "STOP. Kamu tadi hanya menulis niat tanpa memanggil tool, jadi turn berhenti. \
             SEKARANG keluarkan tool call-nya langsung (functionCall) untuk menyelesaikan \
             permintaan saya di atas. Jangan tulis \"let me check\" / \"saya cek sekarang\" \
             lagi, jangan jelaskan niat, langsung panggil tool yang sesuai. \
             Jawab dalam satu bahasa saja (bahasa saya), jangan dobel Inggris+Indonesia. \
             Emit the functionCall NOW instead of describing your intention."}]}));
    }
    if with_tool_config {
        body["toolConfig"] = json!({"functionCallingConfig": {"mode": "ANY"}});
    }
    body
}

/// Run buffered SSE bytes through the DSML transform offline.
fn transform_sse_bytes(bytes: &[u8], declared: &[String]) -> Bytes {
    let mut state = GeminiDsmlState {
        stream: Box::pin(futures_util::stream::empty()),
        buffer: String::new(),
        pending: VecDeque::new(),
        held_text: String::new(),
        holding: false,
        // Buffered path records diagnostics from the bytes instead.
        diag: None,
        diag_call_names: Vec::new(),
        diag_mcp_calls: Vec::new(),
        diag_recorded: false,
        emitted_text: String::new(),
        prev_snapshot: String::new(),
        last_event: None,
        upstream_done: false,
        finished: false,
        declared: declared.to_vec(),
    };
    for line in String::from_utf8_lossy(bytes).lines() {
        if let Some(data) = line.trim().strip_prefix("data:") {
            let data = data.trim();
            if data != "[DONE]" {
                if let Ok(event) = serde_json::from_str::<Value>(data) {
                    state.feed_event(event);
                }
            }
        }
    }
    state.finish();
    let out: String = state.pending.drain(..).collect();
    Bytes::from(out)
}

async fn fetch_gemini(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    body: Vec<u8>,
) -> Option<(StatusCode, bool, Bytes)> {
    let req = client
        .post(url)
        .bearer_auth(api_key)
        .header("x-goog-api-key", api_key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    let resp = tokio::time::timeout(PRIMARY_TIMEOUT, req.send())
        .await
        .ok()?
        .ok()?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let is_sse = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream"));
    let bytes = tokio::time::timeout(PRIMARY_TIMEOUT, resp.bytes())
        .await
        .ok()?
        .ok()?;
    Some((status, is_sse, bytes))
}

fn gemini_buffered_response(
    status: StatusCode,
    is_sse: bool,
    bytes: Bytes,
    declared: &[String],
    diag: Option<(&AgyDiagLog, &'static str)>,
) -> Response {
    if let Some((log, route)) = diag {
        let (names, mcp_calls) = gemini_response_call_names(&bytes, is_sse, declared);
        let (has_call, _) = gemini_response_state(&bytes, is_sse, declared);
        log.record_response_detailed(
            route,
            Some(status.as_u16()),
            Some(has_call),
            &names,
            &mcp_calls,
            None,
        );
    }
    if is_sse {
        let body = transform_sse_bytes(&bytes, declared);
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(body))
            .unwrap_or_else(|_| {
                error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
            })
    } else {
        let body = match serde_json::from_slice::<Value>(&bytes) {
            Ok(mut v) => {
                if transform_gemini_dsml(&mut v, declared) {
                    Bytes::from(v.to_string())
                } else {
                    bytes
                }
            }
            _ => bytes,
        };
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(body))
            .unwrap_or_else(|_| {
                error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
            })
    }
}

/// Gemini generateContent -> OpenAI Chat Completions (for the offline
/// llama-server, which has no Gemini API). Text, functionCall and
/// functionResponse parts are translated; images are dropped (small
/// local models here are text-only).
pub fn gemini_to_chat(body: &Value, model: &str) -> Value {
    let mut messages = Vec::new();
    if let Some(sys) = body.get("systemInstruction") {
        let text: Vec<&str> = sys
            .get("parts")
            .and_then(Value::as_array)
            .map(|ps| ps.iter().filter_map(|p| p.get("text")?.as_str()).collect())
            .unwrap_or_default();
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text.join("\n")}));
        }
    }
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for turn in contents {
            let role = turn.get("role").and_then(Value::as_str).unwrap_or("user");
            let parts = turn
                .get("parts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut text = String::new();
            let mut tool_calls = Vec::new();
            for (i, part) in parts.iter().enumerate() {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                } else if let Some(fc) = part.get("functionCall") {
                    tool_calls.push(json!({
                        "id": fc.get("id").and_then(Value::as_str).map(str::to_string)
                            .unwrap_or_else(|| format!("call_{i}")),
                        "type": "function",
                        "function": {
                            "name": fc.get("name").and_then(Value::as_str).unwrap_or_default(),
                            "arguments": fc.get("args").map(|a| a.to_string()).unwrap_or_else(|| "{}".into()),
                        }
                    }));
                } else if let Some(fr) = part.get("functionResponse") {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": fr.get("id").and_then(Value::as_str).unwrap_or_default(),
                        "name": fr.get("name").and_then(Value::as_str).unwrap_or_default(),
                        "content": fr.get("response").map(|r| r.to_string()).unwrap_or_default(),
                    }));
                }
            }
            if role == "model" {
                let mut msg = json!({"role": "assistant", "content": text});
                if !tool_calls.is_empty() {
                    msg["tool_calls"] = json!(tool_calls);
                }
                messages.push(msg);
            } else if !text.is_empty() {
                messages.push(json!({"role": "user", "content": text}));
            }
        }
    }
    let mut tools = Vec::new();
    if let Some(decls) = body
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|t| t.first())
        .and_then(|t| t.get("functionDeclarations"))
        .and_then(Value::as_array)
    {
        for d in decls {
            tools.push(json!({
                "type": "function",
                "function": {
                    "name": d.get("name").and_then(Value::as_str).unwrap_or_default(),
                    "description": d.get("description").and_then(Value::as_str).unwrap_or_default(),
                    "parameters": d.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}})),
                }
            }));
        }
    }
    let mut out = json!({"model": model, "messages": messages, "stream": false});
    if !tools.is_empty() {
        out["tools"] = json!(tools);
    }
    out
}

/// OpenAI Chat Completions reply -> Gemini generateContent reply.
pub fn chat_to_gemini(chat: &Value) -> Value {
    let msg = chat
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut parts = Vec::new();
    if let Some(text) = msg.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            parts.push(json!({"text": text}));
        }
    }
    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let f = call.get("function").cloned().unwrap_or_else(|| json!({}));
            let args: Value = f
                .get("arguments")
                .and_then(Value::as_str)
                .and_then(|a| serde_json::from_str(a).ok())
                .unwrap_or_else(|| json!({}));
            parts.push(json!({"functionCall": {
                "id": call.get("id").and_then(Value::as_str).unwrap_or_default(),
                "name": f.get("name").and_then(Value::as_str).unwrap_or_default(),
                "args": args,
            }}));
        }
    }
    if parts.is_empty() {
        parts.push(json!({"text": ""}));
    }
    json!({
        "candidates": [{
            "content": {"role": "model", "parts": parts},
            "finishReason": "STOP",
        }],
        "usageMetadata": {
            "promptTokenCount": chat.pointer("/usage/prompt_tokens").cloned().unwrap_or(json!(0)),
            "candidatesTokenCount": chat.pointer("/usage/completion_tokens").cloned().unwrap_or(json!(0)),
        }
    })
}

/// Incremental OpenAI Chat Completions stream -> Gemini events, for
/// the offline AGY route. Text deltas are emitted as they arrive
/// (no full-reply buffering); tool calls accumulate by index and
/// are emitted as functionCall parts at the end, because Gemini
/// wants complete args. Pure state machine for tests.
#[derive(Default)]
struct GeminiChatStream {
    /// (id, name, arguments) per tool-call index, in arrival order.
    tools: Vec<(String, String, String)>,
    usage: Option<Value>,
    finished: bool,
}

impl GeminiChatStream {
    fn text_event(text: &str) -> Value {
        json!({"candidates": [{
            "content": {"role": "model", "parts": [{"text": text}]}
        }]})
    }

    fn feed(&mut self, chunk: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        if let Some(usage) = chunk.get("usage").filter(|u| !u.is_null()) {
            self.usage = Some(usage.clone());
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return out;
        };
        let delta = choice.get("delta").cloned().unwrap_or_else(|| json!({}));
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                out.push(Self::text_event(text));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.tools.len() as u64) as usize;
                while self.tools.len() <= index {
                    self.tools
                        .push((String::new(), String::new(), String::new()));
                }
                let slot = &mut self.tools[index];
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        slot.0 = id.to_string();
                    }
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    if !name.is_empty() {
                        slot.1.push_str(name);
                    }
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    slot.2.push_str(args);
                }
            }
        }
        if choice.get("finish_reason").is_some_and(|r| !r.is_null()) {
            out.extend(self.finish());
        }
        out
    }

    fn finish(&mut self) -> Vec<Value> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut parts: Vec<Value> = Vec::new();
        for (id, name, arguments) in self.tools.drain(..) {
            if name.is_empty() {
                continue;
            }
            let args: Value = serde_json::from_str(&arguments).unwrap_or_else(|_| json!({}));
            parts.push(json!({"functionCall": {"id": id, "name": name, "args": args}}));
        }
        let mut candidate = json!({
            "content": {"role": "model", "parts": parts}
        });
        // No finishReason STOP alongside functionCall parts, or AGY
        // ends the turn instead of executing the tool.
        if candidate["content"]["parts"]
            .as_array()
            .is_some_and(|p| p.is_empty())
        {
            candidate["content"]["parts"] = json!([{"text": ""}]);
            candidate["finishReason"] = json!("STOP");
        }
        let mut event = json!({"candidates": [candidate]});
        if let Some(usage) = self.usage.take() {
            event["usageMetadata"] = json!({
                "promptTokenCount": usage.get("prompt_tokens").cloned().unwrap_or(json!(0)),
                "candidatesTokenCount": usage.get("completion_tokens").cloned().unwrap_or(json!(0)),
            });
        }
        vec![event]
    }
}

struct OfflineGeminiStreamState {
    stream:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    buffer: String,
    translator: GeminiChatStream,
    /// Reused DSML hold/convert layer so a local model emitting
    /// DSML text still becomes real functionCall parts for AGY.
    dsml: GeminiDsmlState,
    upstream_done: bool,
    finished: bool,
}

fn offline_gemini_stream_response(
    resp: reqwest::Response,
    declared: Vec<String>,
    diag: Option<DiagSink>,
) -> Response {
    let state = OfflineGeminiStreamState {
        stream: Box::pin(resp.bytes_stream()),
        buffer: String::new(),
        translator: GeminiChatStream::default(),
        dsml: GeminiDsmlState {
            stream: Box::pin(futures_util::stream::empty()),
            buffer: String::new(),
            pending: VecDeque::new(),
            held_text: String::new(),
            holding: false,
            diag,
            diag_call_names: Vec::new(),
            diag_mcp_calls: Vec::new(),
            diag_recorded: false,
            emitted_text: String::new(),
            prev_snapshot: String::new(),
            last_event: None,
            upstream_done: false,
            finished: false,
            declared,
        },
        upstream_done: false,
        finished: false,
    };
    let stream = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(event) = st.dsml.pending.pop_front() {
                return Some((Ok::<Bytes, std::io::Error>(Bytes::from(event)), st));
            }
            if st.finished {
                return None;
            }
            if st.upstream_done {
                for event in st.translator.finish() {
                    st.dsml.feed_event(event);
                }
                st.dsml.finish();
                st.finished = true;
                continue;
            }
            // Phone inference idle budget between chunks.
            let next = tokio::time::timeout(OFFLINE_TIMEOUT, st.stream.next())
                .await
                .unwrap_or(None);
            match next {
                Some(Ok(bytes)) => {
                    st.buffer.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(pos) = st.buffer.find("\n\n") {
                        let block: String = st.buffer.drain(..pos + 2).collect();
                        for line in block.lines() {
                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                st.upstream_done = true;
                            } else if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                                for event in st.translator.feed(&chunk) {
                                    st.dsml.feed_event(event);
                                }
                            }
                        }
                    }
                }
                Some(Err(_)) | None => {
                    let rest = std::mem::take(&mut st.buffer);
                    for line in rest.lines() {
                        if let Some(data) = line.strip_prefix("data:") {
                            let data = data.trim();
                            if data != "[DONE]" {
                                if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                                    for event in st.translator.feed(&chunk) {
                                        st.dsml.feed_event(event);
                                    }
                                }
                            }
                        }
                    }
                    st.upstream_done = true;
                }
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error")
        })
}

/// AGY Gemini request answered by the offline llama-server.
/// Streaming requests really stream: llama-server is asked for a
/// Chat Completions stream and each chunk is translated to a
/// Gemini SSE event as it arrives, instead of buffering the whole
/// reply and sending one event at the end.
async fn offline_gemini_attempt(
    ctx: &ProxyContext,
    req_value: &Value,
    want_sse: bool,
    declared: &[String],
    diag: Option<&Arc<AgyDiagLog>>,
) -> Result<Response, OfflineFailure> {
    // Diagnostics only for generate calls; countTokens etc. pass
    // through unrecorded (diag = None from the caller).
    let record = |status: Option<u16>, has_call: Option<bool>, names: &[String]| {
        if let Some(log) = diag {
            log.record_response("offline", status, has_call, names);
        }
    };
    let record_detailed =
        |status: Option<u16>, has_call: Option<bool>, names: &[String], mcp: &[String]| {
            if let Some(log) = diag {
                log.record_response_detailed("offline", status, has_call, names, mcp, None);
            }
        };
    if ctx.offline_model.is_empty() {
        return Err(OfflineFailure::Retryable);
    }
    let mut chat_body = gemini_to_chat(req_value, &ctx.offline_model);
    chat_body["stream"] = json!(want_sse);
    if want_sse {
        chat_body["stream_options"] = json!({ "include_usage": true });
    }
    let client = http_client();
    let sent = tokio::time::timeout(
        OFFLINE_TIMEOUT,
        client
            .post(format!(
                "http://127.0.0.1:{}/v1/chat/completions",
                crate::offline::OFFLINE_PORT
            ))
            .bearer_auth(&ctx.offline_key)
            .header(header::CONTENT_TYPE, "application/json")
            .json(&chat_body)
            .send(),
    )
    .await;
    let resp = match sent {
        Ok(Ok(resp)) => resp,
        _ => {
            record(None, None, &[]);
            return Err(OfflineFailure::Retryable);
        }
    };
    if !resp.status().is_success() {
        record(Some(resp.status().as_u16()), None, &[]);
        let bytes = tokio::time::timeout(OFFLINE_TIMEOUT, resp.bytes())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(message) = context_error_message(&value, ctx.offline_ctx) {
                return Err(OfflineFailure::Preserved(gemini_error_response(
                    StatusCode::BAD_REQUEST,
                    &message,
                )));
            }
        }
        return Err(OfflineFailure::Retryable);
    }
    if want_sse {
        return Ok(offline_gemini_stream_response(
            resp,
            declared.to_vec(),
            diag.map(|log| (log.clone(), "offline", 200)),
        ));
    }
    let chat: Value = match tokio::time::timeout(OFFLINE_TIMEOUT, resp.json()).await {
        Ok(Ok(chat)) => chat,
        _ => {
            record(Some(200), None, &[]);
            return Err(OfflineFailure::Retryable);
        }
    };
    let mut gemini = chat_to_gemini(&chat);
    // Capture call_mcp_tool dispatches before the transform
    // rewrites them to the eager name.
    let mcp_calls: Vec<String> = gemini
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| {
                    let mut part = p.clone();
                    rewrite_call_mcp_tool_part(&mut part, declared)
                        .map(|(server, tool)| format!("{server}/{tool}"))
                })
                .collect()
        })
        .unwrap_or_default();
    transform_gemini_dsml(&mut gemini, declared);
    let names: Vec<String> = gemini
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| {
                    p.pointer("/functionCall/name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    record_detailed(Some(200), Some(!names.is_empty()), &names, &mcp_calls);
    Ok(Json(gemini).into_response())
}

/// Gemini-native front for AGY: forwards `/proxy/v1beta/...` to 9router
/// with the model rewritten to the preset combo (see above), streaming
/// the reply back untouched. No NVIDIA translation for Gemini format:
/// a 9router failure is reported as-is instead of silently changing
/// engines.
async fn proxy_gemini_primary(
    state: AppState,
    axum::extract::Path(rest): axum::extract::Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ctx = match proxy_context(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let req_value: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let declared = declared_tool_names(&req_value);
    let guard = gemini_request_needs_guard(&req_value, &declared);
    // AGY-specific model/combo when picked, else the preset model.
    // Requests only reach here from an AGY process spawned in
    // 9router/offline mode; a built-in-source session never points
    // at the proxy, and an already-running proxy session keeps
    // working after a source switch (new source = new session).
    let path = rewrite_gemini_model_path(&rest, ctx.preset.agy_effective_model());
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let url = format!("{}/v1beta/{}{}", ctx.preset.root, path, query);
    let client = http_client();
    // Diagnostics only for generate calls (see proxy_gemini).
    let is_generate = rest.contains("GenerateContent");
    let diag = is_generate.then_some(&state.agy_diag);
    let record = |status: Option<u16>| {
        if let Some(log) = diag {
            log.record_response("nine", status, None, &[]);
        }
    };
    if !guard {
        // Normal chat: stream through untouched (DSML transform only).
        let req = client
            .post(&url)
            .bearer_auth(&ctx.preset.api_key)
            .header("x-goog-api-key", &ctx.preset.api_key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_vec());
        return match tokio::time::timeout(PRIMARY_TIMEOUT, req.send()).await {
            Ok(Ok(resp)) => {
                let is_sse = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("text/event-stream"));
                if is_sse && resp.status().is_success() {
                    let status = resp.status().as_u16();
                    gemini_dsml_stream_response(
                        resp,
                        declared,
                        diag.map(|log| (log.clone(), "nine", status)),
                    )
                } else if resp.status().is_success() {
                    let status = StatusCode::from_u16(resp.status().as_u16())
                        .unwrap_or(StatusCode::BAD_GATEWAY);
                    match resp.bytes().await {
                        Ok(bytes) => gemini_buffered_response(
                            status,
                            false,
                            bytes,
                            &declared,
                            diag.map(|log| (&**log, "nine")),
                        ),
                        Err(_) => {
                            record(Some(status.as_u16()));
                            error_response(
                                ProxyFormat::Chat,
                                StatusCode::BAD_GATEWAY,
                                "could not read 9router reply (AGY Gemini route)",
                            )
                        }
                    }
                } else {
                    // Error body streams through unread: status is
                    // known, functionCall presence is not.
                    record(Some(resp.status().as_u16()));
                    passthrough_response(resp)
                }
            }
            Ok(Err(_)) | Err(_) => {
                record(None);
                error_response(
                    ProxyFormat::Chat,
                    StatusCode::BAD_GATEWAY,
                    "could not reach 9router (AGY Gemini route)",
                )
            }
        };
    }
    // Guarded action request: buffer so an intention-only stall can
    // be retried before AGY ever sees it (v1.4.31).
    let Some((mut status, mut is_sse, mut bytes)) =
        fetch_gemini(&client, &url, &ctx.preset.api_key, body.to_vec()).await
    else {
        record(None);
        return error_response(
            ProxyFormat::Chat,
            StatusCode::BAD_GATEWAY,
            "could not reach 9router (AGY Gemini route)",
        );
    };
    if !status.is_success() {
        return gemini_buffered_response(
            status,
            is_sse,
            bytes,
            &declared,
            diag.map(|log| (&**log, "nine")),
        );
    }
    for attempt in 0..2 {
        let (has_call, text) = gemini_response_state(&bytes, is_sse, &declared);
        if !should_retry_intention(guard, has_call, &text, &declared, attempt) {
            break;
        }
        let retry_any = build_intention_retry_body(&req_value, &text, true);
        let mut got = fetch_gemini(
            &client,
            &url,
            &ctx.preset.api_key,
            retry_any.to_string().into_bytes(),
        )
        .await;
        if got.as_ref().is_none_or(|(st, _, _)| !st.is_success()) {
            // Upstream may reject toolConfig ANY; retry plain.
            let retry_plain = build_intention_retry_body(&req_value, &text, false);
            got = fetch_gemini(
                &client,
                &url,
                &ctx.preset.api_key,
                retry_plain.to_string().into_bytes(),
            )
            .await;
        }
        match got {
            Some((st, sse, b)) if st.is_success() => {
                status = st;
                is_sse = sse;
                bytes = b;
            }
            _ => break,
        }
    }
    gemini_buffered_response(
        status,
        is_sse,
        bytes,
        &declared,
        diag.map(|log| (&**log, "nine")),
    )
}

/// AGY Gemini route with routing mode: offline-only and
/// combo-offline-first try the local GGUF server (translated);
/// combo tries 9router first and falls back to offline on
/// 429/5xx/connect failure.
pub async fn proxy_gemini(
    State(state): State<AppState>,
    axum::extract::Path(rest): axum::extract::Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ctx = match proxy_context(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let mut req_value: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let declared = declared_tool_names(&req_value);
    let want_sse = rest.contains("streamGenerateContent")
        || uri.query().is_some_and(|q| q.contains("alt=sse"));
    // Tahap 5: pick the tool instruction from what AGY actually
    // declared (eager mcp_saisoe_* vs lazy call_mcp_tool) and log
    // the declaration. Only generate calls are logged; countTokens
    // and friends would just be noise. Built-in-login AGY never
    // reaches this proxy, so it produces no entries here by design.
    let is_generate = rest.contains("GenerateContent");
    let body_changed = if is_generate {
        let (instruction_mode, changed) =
            apply_agy_tool_instruction(&mut req_value, &declared);
        // Summarise functionResponses as received (status + id
        // pairing) for diagnostics, then repair pairing so tool
        // results survive the 9router translation.
        let responses = summarize_function_responses(&req_value, &declared);
        state.agy_diag.record_request(
            &ctx.mode,
            want_sse,
            &declared,
            instruction_mode,
            &responses,
        );
        changed || repair_function_call_ids(&mut req_value, &declared)
    } else {
        false
    };
    let diag = is_generate.then_some(&state.agy_diag);
    // Loop guard (phone log v1.4.33: ~100 identical call_mcp_tool
    // requests in 3 minutes): the history already holds
    // MAX_IDENTICAL_TOOL_CALLS identical calls this turn, so answer
    // locally with a clear error instead of another upstream
    // request burning quota.
    if is_generate {
        if let Some((tool, count)) = repeated_tool_loop(&req_value, &declared) {
            state.agy_diag.record_response_detailed(
                &ctx.mode,
                Some(200),
                Some(false),
                &[],
                &[],
                Some((&tool, count as u64)),
            );
            return loop_guard_response(&tool, count, want_sse);
        }
    }
    let body = if body_changed {
        Bytes::from(req_value.to_string())
    } else {
        body
    };
    let mut preserved_offline_error: Option<Response> = None;
    if ctx.mode == "offline" || ctx.mode == "combo_offline" {
        match offline_gemini_attempt(&ctx, &req_value, want_sse, &declared, diag).await {
            Ok(resp) => {
                state.record_proxy_route("offline");
                return resp;
            }
            Err(OfflineFailure::Preserved(resp)) => {
                if ctx.mode == "offline" {
                    return resp;
                }
                preserved_offline_error = Some(resp);
            }
            Err(OfflineFailure::Retryable) => {}
        }
        if ctx.mode == "offline" {
            return error_response(
                ProxyFormat::Chat,
                StatusCode::BAD_GATEWAY,
                "offline GGUF server is not running (Settings -> Models -> Offline: Start)",
            );
        }
    }
    let resp =
        proxy_gemini_primary(state.clone(), axum::extract::Path(rest), uri, headers, body).await;
    if ctx.mode == "combo" && (resp.status().as_u16() == 429 || resp.status().as_u16() >= 500) {
        match offline_gemini_attempt(&ctx, &req_value, want_sse, &declared, diag).await {
            Ok(offline_resp) => {
                state.record_proxy_route("offline");
                return offline_resp;
            }
            Err(OfflineFailure::Preserved(preserved)) => return preserved,
            Err(OfflineFailure::Retryable) => {}
        }
    }
    if resp.status().is_success() {
        state.record_proxy_route("nine");
        return resp;
    }
    // combo_offline: 9router failed too; the clear offline error
    // (e.g. context too long) beats a generic gateway error.
    if let Some(preserved) = preserved_offline_error {
        if resp.status().as_u16() == 429 || resp.status().as_u16() >= 500 {
            return preserved;
        }
    }
    resp
}

/// `GET /proxy/v1beta/models`: model discovery for AGY. In offline
/// mode this lists the downloaded GGUF models (selected first),
/// never the 9router combo; combo modes list the combo plus the
/// offline model so the picker can show both.
pub async fn proxy_gemini_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let ctx = match proxy_context(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    Json(gemini_model_catalog(
        &ctx.mode,
        ctx.preset.agy_effective_model(),
        &ctx.offline_model,
        &ctx.offline_models,
        ctx.offline_ctx,
    ))
    .into_response()
}

pub fn gemini_model_catalog(
    mode: &str,
    preset_model: &str,
    offline_model: &str,
    offline_models: &[String],
    offline_ctx: u32,
) -> Value {
    fn entry(name: &str, display: String, ctx: Option<u32>) -> Value {
        let mut v = json!({
            "name": format!("models/{name}"),
            "displayName": display,
            "supportedGenerationMethods": ["generateContent", "streamGenerateContent", "countTokens"]
        });
        if let Some(ctx) = ctx {
            v["inputTokenLimit"] = json!(ctx);
        }
        v
    }
    let mut models = Vec::new();
    if mode != "offline" && !preset_model.trim().is_empty() {
        models.push(entry(
            preset_model,
            format!("9router ({preset_model})"),
            None,
        ));
    }
    if mode != "nine" {
        // Selected model first, then the other downloaded GGUFs.
        let mut names: Vec<&str> = Vec::new();
        if !offline_model.trim().is_empty() {
            names.push(offline_model);
        }
        for name in offline_models {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        for name in names {
            models.push(entry(
                name,
                format!("Offline GGUF ({name})"),
                Some(offline_ctx),
            ));
        }
    }
    json!({ "models": models })
}

/// Model catalog served locally at `/proxy/v1/models` (the model
/// picker engines discover from). Offline mode lists only the
/// downloaded GGUF models with the real llama-server context,
/// selected first; other modes list the 9router combo, the NVIDIA
/// backup, and (combo) the offline model. Cloud context/output
/// limits are conservative defaults, not provider data.
pub fn model_catalog(
    mode: &str,
    preset_model: &str,
    nvidia_model: Option<&str>,
    offline_model: &str,
    offline_models: &[String],
    offline_ctx: u32,
) -> Value {
    fn entry(id: &str, owned_by: &str, context: u64, output: u64) -> Value {
        json!({
            "id": id,
            "object": "model",
            "created": 0,
            "owned_by": owned_by,
            "created_at": "1970-01-01T00:00:00Z",
            "display_name": id,
            "type": "model",
            "apiBackend": "responses",
            "supportsReasoning": true,
            "supportsReasoningEffort": true,
            "contextWindow": context,
            "maxCompletionTokens": output,
            "limit": { "context": context, "output": output }
        })
    }
    let mut data = Vec::new();
    if mode != "offline" && !preset_model.trim().is_empty() {
        data.push(entry(preset_model, "9router", 200000, 32000));
    }
    if mode != "offline" {
        if let Some(model) = nvidia_model.filter(|m| !m.trim().is_empty()) {
            if model != preset_model {
                data.push(entry(model, "nvidia", 200000, 32000));
            }
        }
    }
    if mode != "nine" {
        let mut names: Vec<&str> = Vec::new();
        if !offline_model.trim().is_empty() {
            names.push(offline_model);
        }
        for name in offline_models {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        for name in names {
            if !data.iter().any(|e| e["id"] == json!(name)) {
                data.push(entry(name, "offline-gguf", u64::from(offline_ctx), 4096));
            }
        }
    }
    let first = data
        .first()
        .and_then(|m| m.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    let last = data
        .last()
        .and_then(|m| m.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "object": "list",
        "data": data,
        "default_model_id": first,
        "first_id": first,
        "last_id": last,
        "has_more": false
    })
}

pub async fn proxy_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let ctx = match proxy_context(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    Json(model_catalog(
        &ctx.mode,
        &ctx.preset.model,
        ctx.nvidia.as_ref().map(|n| n.model.as_str()),
        &ctx.offline_model,
        &ctx.offline_models,
        ctx.offline_ctx,
    ))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_plan_offline_never_falls_back_to_cloud() {
        // Even with NVIDIA configured, offline-only tries nothing else.
        assert_eq!(route_plan("offline", true), vec![Upstream::Offline]);
        assert_eq!(route_plan("offline", false), vec![Upstream::Offline]);
        assert_eq!(
            route_plan("nine", true),
            vec![Upstream::NineRouter, Upstream::Nvidia]
        );
        assert_eq!(route_plan("nine", false), vec![Upstream::NineRouter]);
        assert_eq!(
            route_plan("combo", true),
            vec![Upstream::NineRouter, Upstream::Offline, Upstream::Nvidia]
        );
        assert_eq!(
            route_plan("combo_offline", false),
            vec![Upstream::Offline, Upstream::NineRouter]
        );
    }

    #[tokio::test]
    async fn preserved_nine_router_error_keeps_status_and_message() {
        let body = Bytes::from(r#"{"error":{"message":"quota habis, coba lagi besok"}}"#);
        let resp = PreservedError {
            status: StatusCode::TOO_MANY_REQUESTS,
            content_type: "application/json".into(),
            body: body.clone(),
        }
        .into_response();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        assert_eq!(bytes, body);
    }

    #[test]
    fn gemini_offline_translation_roundtrip() {
        let req = json!({
            "systemInstruction": {"parts": [{"text": "kamu agen"}]},
            "contents": [
                {"role": "user", "parts": [{"text": "cek browser"}]},
                {"role": "model", "parts": [{"functionCall": {"id": "c1", "name": "mcp_saisoe_browser_status", "args": {}}}]},
                {"role": "user", "parts": [{"functionResponse": {"id": "c1", "name": "mcp_saisoe_browser_status", "response": {"ok": true}}}]}
            ],
            "tools": [{"functionDeclarations": [{"name": "mcp_saisoe_browser_status", "description": "status", "parameters": {"type": "object", "properties": {}}}]}]
        });
        let chat = gemini_to_chat(&req, "qwen.gguf");
        assert_eq!(chat["model"], json!("qwen.gguf"));
        assert_eq!(chat["messages"][0]["role"], json!("system"));
        assert_eq!(
            chat["messages"][2]["tool_calls"][0]["function"]["name"],
            json!("mcp_saisoe_browser_status")
        );
        assert_eq!(chat["messages"][3]["role"], json!("tool"));
        assert_eq!(
            chat["tools"][0]["function"]["name"],
            json!("mcp_saisoe_browser_status")
        );
        let reply = json!({"choices": [{"message": {"content": "siap", "tool_calls": [
            {"id": "c2", "type": "function", "function": {"name": "mcp_saisoe_browser_open", "arguments": "{\"url\":\"https://example.com\"}"}}
        ]}}], "usage": {"prompt_tokens": 3, "completion_tokens": 5}});
        let gemini = chat_to_gemini(&reply);
        let parts = &gemini["candidates"][0]["content"]["parts"];
        assert_eq!(parts[0]["text"], json!("siap"));
        assert_eq!(
            parts[1]["functionCall"]["name"],
            json!("mcp_saisoe_browser_open")
        );
        assert_eq!(
            parts[1]["functionCall"]["args"]["url"],
            json!("https://example.com")
        );
    }

    #[test]
    fn model_catalog_lists_combo_and_backup() {
        let catalog = model_catalog("nine", "Buddy", Some("nvidia/model-x"), "", &[], 16384);
        let data = catalog["data"].as_array().unwrap();
        assert_eq!(data.len(), 2);
        assert_eq!(catalog["default_model_id"], json!("Buddy"));
        for entry in data {
            assert_eq!(entry["limit"]["context"], json!(200000));
            assert_eq!(entry["limit"]["output"], json!(32000));
        }
        let solo = model_catalog("nine", "Buddy", None, "", &[], 16384);
        assert_eq!(solo["data"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn context_overflow_error_translated_with_numbers() {
        // llama.cpp shape from Kyra's phone (Codex: 8507 > 4096).
        let body = json!({"error": {
            "code": 400,
            "message": "request (8507 tokens) exceeds the available context size (4096 tokens), try increasing it",
            "type": "exceed_context_size_error",
            "n_prompt_tokens": 8507,
            "n_ctx": 4096
        }});
        let msg = context_error_message(&body, 16384).unwrap();
        assert!(msg.contains("8507"), "{msg}");
        assert!(msg.contains("4096"), "{msg}");
        assert!(msg.contains("16384"), "{msg}");
        assert!(msg.contains("Settings"), "{msg}");
        // Message-only shape (Claude Code: 14782) parses both numbers.
        let body = json!({"error": {"message":
            "request (14782 tokens) exceeds the available context size (4096 tokens), try increasing it"}});
        let msg = context_error_message(&body, 4096).unwrap();
        assert!(msg.contains("14782") && msg.contains("4096"), "{msg}");
        // No numbers at all: configured context fills in.
        let body = json!({"error": {"type": "context_length_exceeded", "message": "context length exceeded"}});
        let msg = context_error_message(&body, 8192).unwrap();
        assert!(msg.contains("8192"), "{msg}");
        // Other errors are not context errors.
        assert!(
            context_error_message(&json!({"error": {"message": "quota habis"}}), 16384).is_none()
        );
        assert!(context_error_message(&json!({"choices": []}), 16384).is_none());
    }

    #[test]
    fn gemini_offline_stream_emits_incrementally_and_accumulates_tools() {
        let mut stream = GeminiChatStream::default();
        // Text arrives chunk by chunk, before any finish.
        let first = stream
            .feed(&json!({"choices": [{"delta": {"content": "Halo "}, "finish_reason": null}]}));
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0]["candidates"][0]["content"]["parts"][0]["text"],
            json!("Halo ")
        );
        assert!(first[0]["candidates"][0].get("finishReason").is_none());
        let second = stream
            .feed(&json!({"choices": [{"delta": {"content": "dunia"}, "finish_reason": null}]}));
        assert_eq!(
            second[0]["candidates"][0]["content"]["parts"][0]["text"],
            json!("dunia")
        );
        // Tool call split across chunks accumulates by index.
        assert!(stream
            .feed(&json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "c1", "function": {"name": "browser_open", "arguments": "{\"url\":"}}
        ]}, "finish_reason": null}]}))
            .is_empty());
        assert!(stream
            .feed(&json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "function": {"arguments": "\"https://example.com\"}"}}
        ]}, "finish_reason": null}]}))
            .is_empty());
        let done = stream.feed(&json!({
            "choices": [{"delta": {}, "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        }));
        assert_eq!(done.len(), 1);
        let parts = &done[0]["candidates"][0]["content"]["parts"];
        assert_eq!(parts[0]["functionCall"]["name"], json!("browser_open"));
        assert_eq!(
            parts[0]["functionCall"]["args"]["url"],
            json!("https://example.com")
        );
        // No STOP next to functionCall (AGY must execute the tool),
        // and finish is idempotent.
        assert!(done[0]["candidates"][0].get("finishReason").is_none());
        assert!(stream.finish().is_empty());

        // Plain text stream ends with STOP + usage.
        let mut plain = GeminiChatStream::default();
        plain.feed(&json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": null}]}));
        let done = plain.feed(&json!({
            "choices": [{"delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1}
        }));
        assert_eq!(done[0]["candidates"][0]["finishReason"], json!("STOP"));
        assert_eq!(done[0]["usageMetadata"]["promptTokenCount"], json!(3));
    }

    #[test]
    fn offline_catalog_lists_only_gguf_selected_first() {
        let downloaded = vec!["a.gguf".to_string(), "b.gguf".to_string()];
        let catalog = model_catalog(
            "offline",
            "Buddy",
            Some("nvidia/x"),
            "b.gguf",
            &downloaded,
            16384,
        );
        let data = catalog["data"].as_array().unwrap();
        let ids: Vec<&str> = data.iter().map(|e| e["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["b.gguf", "a.gguf"]);
        assert_eq!(catalog["default_model_id"], json!("b.gguf"));
        for entry in data {
            assert_eq!(entry["owned_by"], json!("offline-gguf"));
            assert_eq!(entry["limit"]["context"], json!(16384));
        }
        // Selected but nothing downloaded yet: still shows the pick.
        let catalog = model_catalog("offline", "Buddy", None, "b.gguf", &[], 8192);
        assert_eq!(catalog["data"].as_array().unwrap().len(), 1);
        // Combo shows combo + offline; nine shows no offline.
        let combo = model_catalog("combo", "Buddy", None, "b.gguf", &downloaded, 16384);
        let ids: Vec<&str> = combo["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["Buddy", "b.gguf", "a.gguf"]);
        let nine = model_catalog("nine", "Buddy", None, "b.gguf", &downloaded, 16384);
        assert_eq!(nine["data"].as_array().unwrap().len(), 1);

        let gemini = gemini_model_catalog("offline", "Buddy", "b.gguf", &downloaded, 16384);
        let models = gemini["models"].as_array().unwrap();
        assert_eq!(models[0]["name"], json!("models/b.gguf"));
        assert_eq!(models[0]["inputTokenLimit"], json!(16384));
        assert!(models
            .iter()
            .all(|m| !m["name"].as_str().unwrap().contains("Buddy")));
        let gemini_nine = gemini_model_catalog("nine", "Buddy", "b.gguf", &downloaded, 16384);
        assert_eq!(gemini_nine["models"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn gemini_stream_final_stop_event_is_not_dropped() {
        // Text chunk, then a final event with only finishReason:
        // both must reach AGY or the turn never closes.
        let bytes = b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"halo\"}]}}]}\n\ndata: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"\"}]},\"finishReason\":\"STOP\"}]}\n\n";
        let out = String::from_utf8(transform_sse_bytes(bytes, &[]).to_vec()).unwrap();
        assert!(out.contains("halo"), "{out}");
        assert!(out.contains("STOP"), "{out}");
    }

    #[test]
    fn offline_timeout_is_longer_than_cloud() {
        assert!(OFFLINE_TIMEOUT > PRIMARY_TIMEOUT);
        assert_eq!(PRIMARY_TIMEOUT, Duration::from_secs(120));
    }

    #[test]
    fn gemini_model_path_rewritten_to_combo() {
        assert_eq!(
            rewrite_gemini_model_path("models/gemini-4-neon:streamGenerateContent", "Buddy"),
            "models/Buddy:streamGenerateContent"
        );
        assert_eq!(
            rewrite_gemini_model_path("models/gemini-3.8-flash:countTokens", "Buddy"),
            "models/Buddy:countTokens"
        );
        assert_eq!(
            rewrite_gemini_model_path("models/gemini-4-neon", "Buddy"),
            "models/Buddy"
        );
        assert_eq!(
            rewrite_gemini_model_path("models/gemini-4-neon:streamGenerateContent", ""),
            "models/gemini-4-neon:streamGenerateContent"
        );
        assert_eq!(
            rewrite_gemini_model_path("other/path", "Buddy"),
            "other/path"
        );
    }

    #[test]
    fn dsml_text_becomes_function_call() {
        let text = "Sebentar.\n<｜DSML｜tool_calls>\n<｜DSML｜invoke name=\"mcp__saisoe__browser_status\">\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>";
        let (prefix, calls) = dsml_to_function_calls(text, &[]).unwrap();
        assert_eq!(prefix, "Sebentar.");
        assert_eq!(calls[0]["functionCall"]["name"], json!("browser_status"));
        let text2 = "<|DSML|tool_calls><|DSML|invoke name=\"mcp__saisoe__browser_open\"><|DSML|parameter name=\"url\" string=\"true\">https://muvyn.abah.ai.id</|DSML|parameter></|DSML|invoke></|DSML|tool_calls>";
        let (_, calls2) = dsml_to_function_calls(text2, &[]).unwrap();
        assert_eq!(calls2[0]["functionCall"]["name"], json!("browser_open"));
        assert_eq!(
            calls2[0]["functionCall"]["args"]["url"],
            json!("https://muvyn.abah.ai.id")
        );
        assert!(dsml_to_function_calls("halo biasa", &[]).is_none());
        let mut v = json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}]});
        assert!(transform_gemini_dsml(&mut v, &[]));
        assert_eq!(
            v["candidates"][0]["content"]["parts"][1]["functionCall"]["name"],
            json!("browser_status")
        );
        // functionCall responses carry no finishReason STOP, or AGY
        // ends the turn instead of executing the tool.
        assert!(v["candidates"][0].get("finishReason").is_none());
        // Exact variants from Kyra's Poco screenshot (v1.4.25): double
        // pipes with spaces, `calls` wrapper, bare tool name.
        let shot = "< | | DSML | | calls> < | | DSML | | invoke name=\"saisoe_board_read\">\n\n</ | | DSML | | invoke> </ | | DSML | | calls>";
        let (prefix, calls) = dsml_to_function_calls(shot, &[]).unwrap();
        assert_eq!(prefix, "");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["functionCall"]["name"], json!("saisoe_board_read"));
        assert_eq!(calls[0]["functionCall"]["args"], json!({}));
        // Missing wrapper open tag, prose before it.
        let shot2 = "Maaf, saya cek sekarang.\n< | DSML | calls> < | DSML | invoke name=\"saisoe_board_read\">\n</ | DSML | invoke> < | | DSML | | invoke name=\"saisoe_board_write\"> < | | DSML | | parameter name=\"key\" string=\"true\">status</ | | DSML | | parameter> < | | DSML | | parameter name=\"content\" string=\"true\">browser check requested by user</ | | DSML | | parameter> </ | DSML | invoke> </ | DSML | calls>";
        let (prefix, calls) = dsml_to_function_calls(shot2, &[]).unwrap();
        assert_eq!(prefix, "Maaf, saya cek sekarang.");
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[1]["functionCall"]["name"],
            json!("saisoe_board_write")
        );
        assert_eq!(calls[1]["functionCall"]["args"]["key"], json!("status"));
        assert_eq!(
            calls[1]["functionCall"]["args"]["content"],
            json!("browser check requested by user")
        );
        // string="true" keeps a numeric-looking value a string; without
        // it JSON values parse. mcp__saisoe_ single-underscore prefix.
        let shot3 = "<|DSML|calls><|DSML|invoke name=\"mcp__saisoe_browser_open\"><|DSML|parameter name=\"url\" string=\"true\">123</|DSML|parameter><|DSML|parameter name=\"wait\">5</|DSML|parameter></|DSML|invoke></|DSML|calls>";
        let (_, calls) = dsml_to_function_calls(shot3, &[]).unwrap();
        assert_eq!(calls[0]["functionCall"]["name"], json!("browser_open"));
        assert_eq!(calls[0]["functionCall"]["args"]["url"], json!("123"));
        assert_eq!(calls[0]["functionCall"]["args"]["wait"], json!(5));
        // Broken variants from Kyra's v1.4.26 screenshot: missing
        // closing quote with tool name after a stray `>`.
        let broken1 = "<|DSML|calls><|DSML|invoke name=\"mcp_servers> browser_status\">\n</|DSML|invoke></|DSML|calls>";
        let (_, calls) = dsml_to_function_calls(broken1, &[]).unwrap();
        assert_eq!(calls[0]["functionCall"]["name"], json!("browser_status"));
        // mcp_servers__ prefix + inline JSON arguments.
        let broken2 = "<|DSML|calls><|DSML|invoke name=\"mcp_servers__browser_open\">{\"url\":\"https://muvyn.abah.ai.id\"}</|DSML|invoke></|DSML|calls>";
        let (_, calls) = dsml_to_function_calls(broken2, &[]).unwrap();
        assert_eq!(calls[0]["functionCall"]["name"], json!("browser_open"));
        assert_eq!(
            calls[0]["functionCall"]["args"]["url"],
            json!("https://muvyn.abah.ai.id")
        );
        // Broken parameter: name="board":"instructions".
        let broken3 = "<|DSML|calls><|DSML|invoke name=\"saisoe_board_read\"><|DSML|parameter name=\"board\":\"instructions\"></|DSML|parameter></|DSML|invoke></|DSML|calls>";
        let (_, calls) = dsml_to_function_calls(broken3, &[]).unwrap();
        assert_eq!(
            calls[0]["functionCall"]["args"]["board"],
            json!("instructions")
        );
        // Hash-namespaced names from Kyra's v1.4.28 Poco report: AGY
        // declares `saisoe_86a5a797_browser_status`, Buddy mangles it
        // with spaces/dots or drops segments. All must map back to
        // the declared name, with arguments intact.
        let declared = vec![
            "saisoe_86a5a797_browser_status".to_string(),
            "saisoe_86a5a797_browser_open".to_string(),
            "saisoe_86a5a797_saisoe_board_read".to_string(),
            "run_shell_command".to_string(),
        ];
        for raw in [
            "saisoe 86a5a797 browser status",
            "86a5a797 browser status",
            "saisoe 86a5a797.browser status",
            "saisoe_86a5a797_browser_status",
            "saisoe browser status",
            "browser status",
            "browser_status",
        ] {
            let t =
                format!("<|DSML|calls><|DSML|invoke name=\"{raw}\"></|DSML|invoke></|DSML|calls>");
            let (_, calls) = dsml_to_function_calls(&t, &declared).unwrap();
            assert_eq!(
                calls[0]["functionCall"]["name"],
                json!("saisoe_86a5a797_browser_status"),
                "raw name: {raw}"
            );
        }
        // Nested inline JSON arguments survive; board tool keeps its
        // own declared hash name.
        let t = "<|DSML|calls><|DSML|invoke name=\"saisoe 86a5a797 browser open\">{\"url\":\"https://muvyn.abah.ai.id\",\"opts\":{\"wait\":5}}</|DSML|invoke><|DSML|invoke name=\"saisoe_board_read\"><|DSML|parameter name=\"board\" string=\"true\">instructions</|DSML|parameter></|DSML|invoke></|DSML|calls>";
        let (_, calls) = dsml_to_function_calls(t, &declared).unwrap();
        assert_eq!(
            calls[0]["functionCall"]["name"],
            json!("saisoe_86a5a797_browser_open")
        );
        assert_eq!(
            calls[0]["functionCall"]["args"]["url"],
            json!("https://muvyn.abah.ai.id")
        );
        assert_eq!(calls[0]["functionCall"]["args"]["opts"]["wait"], json!(5));
        assert_eq!(
            calls[1]["functionCall"]["name"],
            json!("saisoe_86a5a797_saisoe_board_read")
        );
        assert_eq!(
            calls[1]["functionCall"]["args"]["board"],
            json!("instructions")
        );
        // Unclosed invoke and self-closing invoke are not skipped.
        let t = "Cek.\n<|DSML|calls><|DSML|invoke name=\"86a5a797 browser status\">";
        let (_, calls) = dsml_to_function_calls(t, &declared).unwrap();
        assert_eq!(
            calls[0]["functionCall"]["name"],
            json!("saisoe_86a5a797_browser_status")
        );
        let t =
            "<|DSML|calls><|DSML|invoke name=\"saisoe 86a5a797.browser status\"/></|DSML|calls>";
        let (_, calls) = dsml_to_function_calls(t, &declared).unwrap();
        assert_eq!(
            calls[0]["functionCall"]["name"],
            json!("saisoe_86a5a797_browser_status")
        );
        // Native functionCall parts with a mangled name are repaired.
        let mut v = json!({"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"saisoe 86a5a797 browser status","args":{}}}]}}]});
        assert!(transform_gemini_dsml(&mut v, &declared));
        assert_eq!(
            v["candidates"][0]["content"]["parts"][0]["functionCall"]["name"],
            json!("saisoe_86a5a797_browser_status")
        );
        // PascalCase/camelCase names from Kyra's v1.4.29 Poco report
        // (tool shown failed in AGY): BrowserOpen, BrowserStatus,
        // SaisoeSessionList must map to the declared names, whether
        // AGY declares the eager mcp_saisoe_* form or the old hash
        // form, in DSML text and in native functionCall parts.
        let eager = vec![
            "mcp_saisoe_browser_open".to_string(),
            "mcp_saisoe_browser_status".to_string(),
            "mcp_saisoe_saisoe_session_list".to_string(),
        ];
        for (raw, want) in [
            ("BrowserOpen", "mcp_saisoe_browser_open"),
            ("BrowserStatus", "mcp_saisoe_browser_status"),
            ("SaisoeSessionList", "mcp_saisoe_saisoe_session_list"),
            ("browserOpen", "mcp_saisoe_browser_open"),
            ("McpSaisoeBrowserOpen", "mcp_saisoe_browser_open"),
        ] {
            assert_eq!(normalize_tool_name(raw, &eager), want, "raw: {raw}");
            let t =
                format!("<|DSML|calls><|DSML|invoke name=\"{raw}\"></|DSML|invoke></|DSML|calls>");
            let (_, calls) = dsml_to_function_calls(&t, &eager).unwrap();
            assert_eq!(calls[0]["functionCall"]["name"], json!(want), "raw: {raw}");
            let mut v = json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"functionCall":{"name":raw,"args":{}}}]}}]});
            assert!(transform_gemini_dsml(&mut v, &eager));
            assert_eq!(
                v["candidates"][0]["content"]["parts"][0]["functionCall"]["name"],
                json!(want),
                "raw: {raw}"
            );
            assert!(v["candidates"][0].get("finishReason").is_none());
        }
        assert_eq!(
            normalize_tool_name("BrowserOpen", &declared),
            "saisoe_86a5a797_browser_open"
        );
        // Already-emitted prose is not repeated with the converted call.
        assert_eq!(
            strip_already_emitted("Halo dunia. Cek browser.", "Halo dunia."),
            "Cek browser."
        );
        assert_eq!(strip_already_emitted("Halo dunia.", "Halo dunia."), "");

        // Full AGY simulation (Kyra's required proof): request declares
        // the eager name, model replies DSML + PascalCase BrowserOpen.
        // Proxy output must be one functionCall with the exact declared
        // name, intact args, the prose exactly once, no finishReason.
        let req = json!({"tools":[{"functionDeclarations":[
            {"name":"mcp_saisoe_browser_open"},
            {"name":"mcp_saisoe_browser_status"}
        ]}]});
        let declared2 = declared_tool_names(&req);
        let mut v = json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[
            {"text":"Saya buka sekarang.\n<|DSML|calls><|DSML|invoke name=\"BrowserOpen\"><|DSML|parameter name=\"url\" string=\"true\">https://muvyn.abah.ai.id</|DSML|parameter></|DSML|invoke></|DSML|calls>"}
        ]}}]});
        assert!(transform_gemini_dsml(&mut v, &declared2));
        let parts = v["candidates"][0]["content"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "{v}");
        assert_eq!(parts[0]["text"], json!("Saya buka sekarang."));
        assert_eq!(parts[1]["functionCall"]["name"], json!("mcp_saisoe_browser_open"));
        assert_eq!(
            parts[1]["functionCall"]["args"]["url"],
            json!("https://muvyn.abah.ai.id")
        );
        assert!(v["candidates"][0].get("finishReason").is_none());

        // Declared names are read from the Gemini request tools.
        let req =
            json!({"tools":[{"functionDeclarations":[{"name":"saisoe_86a5a797_browser_status"}]}]});
        assert_eq!(
            declared_tool_names(&req),
            vec!["saisoe_86a5a797_browser_status"]
        );
        // Unparseable DSML becomes a short notice, never raw markup.
        let mut v = json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Sebentar.\n<|DSML|calls><|DSML|invoke name=\"???\">garbage"}]}}]});
        assert!(transform_gemini_dsml(&mut v, &[]));
        let out = v["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(out.contains("Sebentar."), "{out}");
        assert!(out.contains("unreadable tool call"), "{out}");
        assert!(!out.contains("DSML"), "{out}");
    }

    #[test]
    fn parse_keys_lines_commas_dedupe() {
        assert_eq!(
            parse_keys(" nvapi-a \nnvapi-b\r\nnvapi-a\n\nnvapi-c, nvapi-d "),
            vec!["nvapi-a", "nvapi-b", "nvapi-c", "nvapi-d"]
        );
        assert!(parse_keys(" \n ").is_empty());
    }

    #[test]
    fn key_pool_rotates_and_cools_down() {
        let pool = KeyPool::default();
        let keys = vec!["k1".to_string(), "k2".to_string(), "k3".to_string()];
        let now = Instant::now();
        assert_eq!(pool.order(&keys, now), vec!["k1", "k2", "k3"]);
        assert_eq!(pool.order(&keys, now), vec!["k2", "k3", "k1"]);
        pool.cooldown("k3", now);
        assert!(pool.is_cooling("k3", now));
        // Next cursor is k3, but it is cooling so it goes last.
        assert_eq!(pool.order(&keys, now), vec!["k1", "k2", "k3"]);
        assert!(!pool.is_cooling("k3", now + KEY_COOLDOWN + Duration::from_secs(1)));
    }

    #[test]
    fn anthropic_request_translation_with_tools() {
        let body = json!({
            "model": "Buddy",
            "system": [{ "type": "text", "text": "be brief" }],
            "max_tokens": 512,
            "messages": [
                { "role": "user", "content": "fix it" },
                { "role": "assistant", "content": [
                    { "type": "thinking", "thinking": "secret thoughts" },
                    { "type": "text", "text": "looking" },
                    { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "ls" } }
                ]},
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": "file.txt" }
                ]}
            ],
            "tools": [{
                "name": "Bash", "description": "run",
                "input_schema": { "type": "object", "properties": { "command": { "type": "string" } } }
            }],
            "tool_choice": { "type": "auto" }
        });
        let chat = anthropic_to_chat(&body, "nvidia/model-x");
        assert_eq!(chat["model"], "nvidia/model-x");
        assert_eq!(chat["max_tokens"], 512);
        let msgs = chat["messages"].as_array().unwrap();
        assert_eq!(msgs[0], json!({ "role": "system", "content": "be brief" }));
        assert_eq!(msgs[1]["content"], "fix it");
        assert_eq!(msgs[2]["content"], "looking");
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "Bash");
        assert_eq!(
            msgs[2]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "toolu_1");
        assert_eq!(msgs[3]["content"], "file.txt");
        assert!(!chat.to_string().contains("secret thoughts"));
        assert_eq!(chat["tools"][0]["function"]["name"], "Bash");
        assert_eq!(chat["tools"][0]["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn anthropic_response_translation_with_tool_call() {
        let chat = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "message": {
                    "role": "assistant", "content": null,
                    "tool_calls": [{
                        "id": "call_9", "type": "function",
                        "function": { "name": "Read", "arguments": "{\"path\":\"a.txt\"}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
        });
        let out = chat_to_anthropic(&chat, "Buddy");
        assert_eq!(out["model"], "Buddy");
        assert_eq!(out["stop_reason"], "tool_use");
        assert_eq!(out["content"][0]["type"], "tool_use");
        assert_eq!(out["content"][0]["id"], "call_9");
        assert_eq!(out["content"][0]["input"]["path"], "a.txt");
        assert_eq!(out["usage"]["input_tokens"], 10);
    }

    #[test]
    fn responses_request_translation() {
        let body = json!({
            "model": "Buddy",
            "instructions": "you are codex",
            "input": [
                { "type": "message", "role": "user",
                  "content": [{ "type": "input_text", "text": "hi" }] },
                { "type": "function_call", "call_id": "c1", "name": "shell",
                  "arguments": "{\"cmd\":\"ls\"}" },
                { "type": "function_call_output", "call_id": "c1", "output": "done" }
            ],
            "tools": [{ "type": "function", "name": "shell", "description": "run",
                        "parameters": { "type": "object" } }],
            "max_output_tokens": 256
        });
        let chat = responses_to_chat(&body, "nvidia/model-x");
        let msgs = chat["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["content"], "hi");
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "c1");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["content"], "done");
        assert_eq!(chat["tools"][0]["function"]["name"], "shell");
        assert_eq!(chat["max_tokens"], 256);

        let resp = chat_to_responses(
            &json!({
                "choices": [{ "message": { "content": "hello" }, "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 3, "completion_tokens": 2 }
            }),
            "Buddy",
        );
        assert_eq!(resp["status"], "completed");
        assert_eq!(resp["output"][0]["content"][0]["text"], "hello");
        assert_eq!(resp["usage"]["total_tokens"], 5);
    }

    #[test]
    fn anthropic_stream_event_sequence() {
        let mut t = AnthropicStream::new("Buddy");
        let mut events = Vec::new();
        events.extend(t.feed(&json!({
            "choices": [{ "delta": { "content": "Hel" }, "finish_reason": null }]
        })));
        events.extend(t.feed(&json!({
            "choices": [{ "delta": { "content": "lo" }, "finish_reason": null }]
        })));
        events.extend(t.feed(&json!({
            "choices": [{
                "delta": { "tool_calls": [{
                    "index": 0, "id": "call_1",
                    "function": { "name": "Bash", "arguments": "{\"command\":" }
                }]},
                "finish_reason": null
            }]
        })));
        events.extend(t.feed(&json!({
            "choices": [{
                "delta": { "tool_calls": [{
                    "index": 0, "function": { "arguments": "\"ls\"}" }
                }]},
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 7, "completion_tokens": 4 }
        })));
        events.extend(t.finish());
        let joined = events.concat();
        for needle in [
            "event: message_start",
            "\"text\":\"Hel\"",
            "\"name\":\"Bash\"",
            "input_json_delta",
            "\"stop_reason\":\"tool_use\"",
            "event: message_stop",
        ] {
            assert!(joined.contains(needle), "missing {needle} in {joined}");
        }
        // Order: start < text block < tool block < delta < stop.
        let pos = |n: &str| joined.find(n).unwrap();
        assert!(pos("message_start") < pos("text_delta"));
        assert!(pos("text_delta") < pos("tool_use"));
        assert!(pos("tool_use") < pos("message_delta"));
        assert!(pos("message_delta") < pos("message_stop"));
    }

    #[test]
    fn responses_stream_event_sequence() {
        let mut t = ResponsesStream::new("Buddy");
        let mut events = Vec::new();
        events.extend(t.feed(&json!({
            "choices": [{ "delta": { "content": "hi" }, "finish_reason": null }]
        })));
        events.extend(t.feed(&json!({
            "choices": [{
                "delta": { "tool_calls": [{
                    "index": 0, "id": "c1",
                    "function": { "name": "shell", "arguments": "{}" }
                }]},
                "finish_reason": "tool_calls"
            }]
        })));
        events.extend(t.finish());
        let joined = events.concat();
        for needle in [
            "response.created",
            "response.output_text.delta",
            "response.function_call_arguments.delta",
            "response.completed",
            "\"name\":\"shell\"",
        ] {
            assert!(joined.contains(needle), "missing {needle} in {joined}");
        }
    }
    #[test]
    fn intention_only_stall_detected_and_retried() {
        // Exact v1.4.30 Poco replies: correct tool name known, but
        // only intention written, turn stopped, no tool call.
        let declared = vec![
            "mcp_saisoe_browser_status".to_string(),
            "mcp_saisoe_browser_open".to_string(),
        ];
        for text in [
            "Let me check the browser status and tool availability directly.",
            "Ada. Saya bisa memakai browser bawaan lewat MCP saisoe. Saya cek langsung dulu apakah tool-nya bisa diakses sekarang.\n\nLet me check the browser status and tool availability directly.",
            "Karena saya belum benar-benar memanggil tool mcp_saisoe_browser_status; saya sempat hanya menulis niatnya. Saya jalankan sekarang langsung.\n\nDone checking the browser status.\n\nLet me verify the browser tools are reachable and working now.",
            "Maaf, saya berhenti karena tidak ada tool call yang benar-benar terkirim. Sekarang saya panggil tool browser-nya secara langsung.\n\nChecking the browser tool availability directly now.\n\nLet me call the browser status tool now.",
        ] {
            assert!(is_intent_only_text(text, &declared), "not detected: {text}");
            assert!(should_retry_intention(true, false, text, &declared, 0));
            assert!(should_retry_intention(true, false, text, &declared, 1));
            assert!(!should_retry_intention(true, false, text, &declared, 2), "max 2 retries");
        }
        // A reply that actually calls a tool is never retried.
        assert!(!should_retry_intention(true, true, "Let me check now.", &declared, 0));
        // Unguarded (normal chat) is never retried.
        assert!(!should_retry_intention(false, false, "Let me check now.", &declared, 0));
    }

    #[test]
    fn normal_chat_not_guarded_not_retried() {
        let declared = vec!["mcp_saisoe_browser_open".to_string()];
        // Real answers are not intention stalls.
        for text in [
            "Browser bawaan bisa membuka halaman web, membaca teks, klik, dan screenshot.",
            "Halo! Ada yang bisa saya bantu?",
            "Let me explain how photosynthesis works: plants convert sunlight, water and carbon dioxide into oxygen and glucose through a two-stage process in the chloroplasts.",
        ] {
            assert!(!is_intent_only_text(text, &declared), "false positive: {text}");
        }
        // Chat request without action keywords: no guard, streams.
        let chat = json!({"contents":[{"role":"user","parts":[{"text":"halo, apa kabar?"}]}],
            "tools":[{"functionDeclarations":[{"name":"mcp_saisoe_browser_open"}]}]});
        assert!(!gemini_request_needs_guard(&chat, &declared));
        // No tools declared: never guarded even for action words.
        let no_tools = json!({"contents":[{"role":"user","parts":[{"text":"cek browser kamu"}]}]});
        assert!(!gemini_request_needs_guard(&no_tools, &[]));
        // Action request with tools: guarded.
        let action = json!({"contents":[{"role":"user","parts":[{"text":"cek kemampuan browsing kamu"}]}],
            "tools":[{"functionDeclarations":[{"name":"mcp_saisoe_browser_open"}]}]});
        assert!(gemini_request_needs_guard(&action, &declared));
        // Follow-up after a stalled model turn: guarded even though
        // the user only asks why it stopped.
        let followup = json!({"contents":[
            {"role":"user","parts":[{"text":"cek browser"}]},
            {"role":"model","parts":[{"text":"Let me check the browser status now."}]},
            {"role":"user","parts":[{"text":"kenapa berhenti terus sih?!"}]}],
            "tools":[{"functionDeclarations":[{"name":"mcp_saisoe_browser_open"}]}]});
        assert!(gemini_request_needs_guard(&followup, &declared));
    }

    #[test]
    fn intention_retry_body_forces_tool_call() {
        let orig = json!({"contents":[{"role":"user","parts":[{"text":"cek browser"}]}],
            "tools":[{"functionDeclarations":[{"name":"mcp_saisoe_browser_status"}]}]});
        let retry = build_intention_retry_body(&orig, "Let me check now.", true);
        assert_eq!(retry["toolConfig"]["functionCallingConfig"]["mode"], json!("ANY"));
        let contents = retry["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[1]["role"], json!("model"));
        assert!(contents[2]["parts"][0]["text"].as_str().unwrap().contains("functionCall"));
        let plain = build_intention_retry_body(&orig, "Let me check now.", false);
        assert!(plain.get("toolConfig").is_none());
    }

    #[test]
    fn buffered_response_state_and_transform() {
        let declared = vec!["mcp_saisoe_browser_status".to_string()];
        // Intention-only SSE: no call, text extracted.
        let sse = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Let me check the browser status now.\"}]},\"finishReason\":\"STOP\"}]}\n\n";
        let (has_call, text) = gemini_response_state(sse.as_bytes(), true, &declared);
        assert!(!has_call);
        assert!(is_intent_only_text(&text, &declared));
        // Retry reply with a real functionCall: call detected, and
        // the buffered transform passes it through.
        let sse2 = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"mcp_saisoe_browser_status\",\"args\":{}}}]}}]}\n\n";
        let (has_call2, _) = gemini_response_state(sse2.as_bytes(), true, &declared);
        assert!(has_call2);
        let out = transform_sse_bytes(sse2.as_bytes(), &declared);
        assert!(String::from_utf8_lossy(&out).contains("mcp_saisoe_browser_status"));
        // DSML in buffered SSE counts as a call and converts.
        let sse3 = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Cek. <|DSML|calls><|DSML|invoke name=\\\"BrowserStatus\\\"></|DSML|invoke></|DSML|calls>\"}]}}]}\n\n";
        let (has_call3, _) = gemini_response_state(sse3.as_bytes(), true, &declared);
        assert!(has_call3);
        let out3 = transform_sse_bytes(sse3.as_bytes(), &declared);
        let out3 = String::from_utf8_lossy(&out3);
        assert!(
            out3.contains("functionCall") && out3.contains("mcp_saisoe_browser_status"),
            "{out3}"
        );
    }

    #[test]
    fn agy_lazy_instruction_only_when_no_eager_names_declared() {
        // Eager: mcp_saisoe_* declared -> body untouched, exact-name
        // instruction stands as before.
        let mut eager_body = json!({"systemInstruction":{"parts":[{"text":"sys"}]},
            "contents":[{"role":"user","parts":[{"text":"cek browser"}]}],
            "tools":[{"functionDeclarations":[
                {"name":"mcp_saisoe_browser_status"},
                {"name":"call_mcp_tool"}]}]});
        let declared = declared_tool_names(&eager_body);
        let before = eager_body.clone();
        assert_eq!(
            apply_agy_tool_instruction(&mut eager_body, &declared),
            ("eager_exact", false)
        );
        assert_eq!(eager_body, before);

        // Lazy: no mcp_saisoe_*, call_mcp_tool declared with its own
        // schema field names -> instruction uses those exact fields,
        // ServerName "saisoe", plain ToolName example.
        let mut lazy_body = json!({"systemInstruction":{"parts":[{"text":"sys"}]},
            "contents":[{"role":"user","parts":[{"text":"cek browser"}]}],
            "tools":[{"functionDeclarations":[
                {"name":"view_file"},
                {"name":"call_mcp_tool","parameters":{"type":"object","properties":{
                    "ServerName":{"type":"string"},
                    "ToolName":{"type":"string"},
                    "Arguments":{"type":"object"}}}}]}]});
        let declared = declared_tool_names(&lazy_body);
        assert_eq!(
            apply_agy_tool_instruction(&mut lazy_body, &declared),
            ("lazy_call_mcp_tool", true)
        );
        let parts = lazy_body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        let injected = parts[1]["text"].as_str().unwrap();
        assert!(injected.contains(AGY_LAZY_MARKER));
        assert!(injected.contains("ServerName=\"saisoe\""));
        assert!(injected.contains("ToolName=\"browser_status\""));
        assert!(injected.contains("browser_open"));
        assert!(injected.contains("do NOT invent mcp_saisoe_*"));
        // Idempotent: a replayed/retried body is not annotated twice.
        assert_eq!(
            apply_agy_tool_instruction(&mut lazy_body, &declared),
            ("lazy_call_mcp_tool", false)
        );
        assert_eq!(
            lazy_body["systemInstruction"]["parts"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        // The offline translation carries the injected instruction.
        let chat = gemini_to_chat(&lazy_body, "local.gguf");
        assert!(chat["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("call_mcp_tool"));

        // Neither eager nor call_mcp_tool: nothing to direct the
        // model to; body untouched, mode says so for the log.
        let mut none_body = json!({"contents":[{"role":"user","parts":[{"text":"halo"}]}],
            "tools":[{"functionDeclarations":[{"name":"view_file"}]}]});
        let declared = declared_tool_names(&none_body);
        let before = none_body.clone();
        assert_eq!(
            apply_agy_tool_instruction(&mut none_body, &declared),
            ("none_declared", false)
        );
        assert_eq!(none_body, before);

        // Lazy without a systemInstruction: one is created.
        let mut bare = json!({"contents":[],
            "tools":[{"functionDeclarations":[{"name":"call_mcp_tool"}]}]});
        let declared = declared_tool_names(&bare);
        assert_eq!(
            apply_agy_tool_instruction(&mut bare, &declared),
            ("lazy_call_mcp_tool", true)
        );
        assert!(bare["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("ServerName=\"saisoe\""));
    }

    #[test]
    fn call_mcp_tool_rewritten_to_eager_when_declared() {
        // Phone log v1.4.33: mcp_saisoe_* present, model still
        // dispatched via call_mcp_tool and looped.
        let declared = vec![
            "mcp_saisoe_browser_status".to_string(),
            "mcp_saisoe_browser_open".to_string(),
            "mcp_saisoe_saisoe_board_read".to_string(),
            "call_mcp_tool".to_string(),
        ];
        let mut v = json!({"candidates":[{"content":{"role":"model","parts":[
            {"functionCall":{"name":"call_mcp_tool","args":{
                "ServerName":"saisoe","ToolName":"browser_status","Arguments":{}}}}]}}]});
        assert!(transform_gemini_dsml(&mut v, &declared));
        let call = &v["candidates"][0]["content"]["parts"][0]["functionCall"];
        assert_eq!(call["name"], json!("mcp_saisoe_browser_status"));
        assert_eq!(call["args"], json!({}));

        // Argument spelling variants + JSON-string Arguments.
        for args in [
            json!({"server_name":"saisoe","tool_name":"browser_open",
                   "arguments":"{\"url\":\"https://muvyn.abah.ai.id\"}"}),
            json!({"server":"saisoe","tool":"browser_open",
                   "args":{"url":"https://muvyn.abah.ai.id"}}),
            json!({"ServerName":"saisoe","ToolName":"browser_open",
                   "url":"https://muvyn.abah.ai.id","toolSummary":"open"}),
        ] {
            let mut part = json!({"functionCall":{"id":"c1","name":"call_mcp_tool","args":args}});
            assert_eq!(
                rewrite_call_mcp_tool_part(&mut part, &declared),
                Some(("saisoe".to_string(), "browser_open".to_string()))
            );
            assert_eq!(part["functionCall"]["name"], json!("mcp_saisoe_browser_open"));
            assert_eq!(
                part["functionCall"]["args"]["url"],
                json!("https://muvyn.abah.ai.id")
            );
            assert_eq!(part["functionCall"]["id"], json!("c1"));
        }

        // saisoe_* plain name maps to the doubled eager name.
        let mut part = json!({"functionCall":{"name":"call_mcp_tool","args":{
            "ServerName":"saisoe","ToolName":"saisoe_board_read","Arguments":{"key":"x"}}}});
        rewrite_call_mcp_tool_part(&mut part, &declared);
        assert_eq!(
            part["functionCall"]["name"],
            json!("mcp_saisoe_saisoe_board_read")
        );

        // Lazy-only session (no eager declared): dispatch stands.
        let lazy_declared = vec!["call_mcp_tool".to_string()];
        let mut part = json!({"functionCall":{"name":"call_mcp_tool","args":{
            "ServerName":"saisoe","ToolName":"browser_status"}}});
        assert_eq!(
            rewrite_call_mcp_tool_part(&mut part, &lazy_declared),
            Some(("saisoe".to_string(), "browser_status".to_string()))
        );
        assert_eq!(part["functionCall"]["name"], json!("call_mcp_tool"));

        // Other servers are never rewritten.
        let mut part = json!({"functionCall":{"name":"call_mcp_tool","args":{
            "ServerName":"context7","ToolName":"browser_status"}}});
        rewrite_call_mcp_tool_part(&mut part, &declared);
        assert_eq!(part["functionCall"]["name"], json!("call_mcp_tool"));

        // DSML-emitted call_mcp_tool rewrites too.
        let text = "<｜DSML｜function_calls><｜DSML｜invoke name=\"call_mcp_tool\">\
            <｜DSML｜parameter name=\"ServerName\" string=\"true\">saisoe</｜DSML｜parameter>\
            <｜DSML｜parameter name=\"ToolName\" string=\"true\">browser_status</｜DSML｜parameter>\
            </｜DSML｜invoke></｜DSML｜function_calls>";
        let mut v = json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}]});
        assert!(transform_gemini_dsml(&mut v, &declared));
        assert_eq!(
            v["candidates"][0]["content"]["parts"][0]["functionCall"]["name"],
            json!("mcp_saisoe_browser_status")
        );
    }

    #[test]
    fn repeated_identical_tool_calls_trip_loop_guard() {
        // Phone log v1.4.33 pattern: call_mcp_tool saisoe/
        // browser_status alternating with direct
        // mcp_saisoe_browser_status, ~100 requests in 3 minutes.
        // Both spellings are the same executed call.
        let declared = vec![
            "mcp_saisoe_browser_status".to_string(),
            "call_mcp_tool".to_string(),
        ];
        let mut contents = vec![json!({"role":"user","parts":[{"text":"cek browser"}]})];
        for i in 0..MAX_IDENTICAL_TOOL_CALLS {
            let call = if i % 2 == 0 {
                json!({"functionCall":{"name":"call_mcp_tool","args":{
                    "ServerName":"saisoe","ToolName":"browser_status","Arguments":{}}}})
            } else {
                json!({"functionCall":{"name":"mcp_saisoe_browser_status","args":{}}})
            };
            contents.push(json!({"role":"model","parts":[call]}));
            contents.push(json!({"role":"user","parts":[
                {"functionResponse":{"name":"mcp_saisoe_browser_status",
                 "response":{"ok":true}}}]}));
        }
        let body = json!({"contents": contents.clone()});
        assert_eq!(
            repeated_tool_loop(&body, &declared),
            Some(("mcp_saisoe_browser_status".to_string(), MAX_IDENTICAL_TOOL_CALLS))
        );

        // Below the limit: no guard.
        let mut few = vec![json!({"role":"user","parts":[{"text":"cek browser"}]})];
        for _ in 0..(MAX_IDENTICAL_TOOL_CALLS - 1) {
            few.push(json!({"role":"model","parts":[
                {"functionCall":{"name":"mcp_saisoe_browser_status","args":{}}}]}));
            few.push(json!({"role":"user","parts":[
                {"functionResponse":{"name":"mcp_saisoe_browser_status","response":{}}}]}));
        }
        assert_eq!(repeated_tool_loop(&json!({"contents": few}), &declared), None);

        // A new plain user message resets the turn.
        let mut reset = contents.clone();
        reset.push(json!({"role":"user","parts":[{"text":"coba lagi"}]}));
        assert_eq!(repeated_tool_loop(&json!({"contents": reset}), &declared), None);

        // Same tool, different arguments: progress, not a loop.
        let mut varied = vec![json!({"role":"user","parts":[{"text":"buka halaman"}]})];
        for i in 0..MAX_IDENTICAL_TOOL_CALLS {
            varied.push(json!({"role":"model","parts":[
                {"functionCall":{"name":"mcp_saisoe_browser_open",
                 "args":{"url": format!("https://example.com/{i}")}}}]}));
        }
        let declared_open = vec!["mcp_saisoe_browser_open".to_string()];
        assert_eq!(
            repeated_tool_loop(&json!({"contents": varied}), &declared_open),
            None
        );

        // Same call repeated but not consecutively (another call
        // in between): not the >5-in-a-row loop.
        let mut alternating = vec![json!({"role":"user","parts":[{"text":"cek"}]})];
        for _ in 0..MAX_IDENTICAL_TOOL_CALLS {
            alternating.push(json!({"role":"model","parts":[
                {"functionCall":{"name":"mcp_saisoe_browser_status","args":{}}}]}));
            alternating.push(json!({"role":"model","parts":[
                {"functionCall":{"name":"mcp_saisoe_browser_open",
                 "args":{"url":"https://example.com"}}}]}));
        }
        let declared_both = vec![
            "mcp_saisoe_browser_status".to_string(),
            "mcp_saisoe_browser_open".to_string(),
        ];
        assert_eq!(
            repeated_tool_loop(&json!({"contents": alternating}), &declared_both),
            None
        );
    }

    #[test]
    fn function_call_ids_stable_and_responses_paired() {
        let declared = vec![
            "mcp_saisoe_browser_status".to_string(),
            "call_mcp_tool".to_string(),
        ];
        // DSML-converted call has no id: transform assigns a
        // stable one (same input, same id).
        let text = "<｜DSML｜function_calls><｜DSML｜invoke name=\"call_mcp_tool\">\
            <｜DSML｜parameter name=\"ServerName\" string=\"true\">saisoe</｜DSML｜parameter>\
            <｜DSML｜parameter name=\"ToolName\" string=\"true\">browser_status</｜DSML｜parameter>\
            </｜DSML｜invoke></｜DSML｜function_calls>";
        let make = || {
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}]})
        };
        let (mut a, mut b) = (make(), make());
        transform_gemini_dsml(&mut a, &declared);
        transform_gemini_dsml(&mut b, &declared);
        let id_a = a["candidates"][0]["content"]["parts"][0]["functionCall"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(id_a.starts_with("call_") && id_a.len() > 8);
        assert_eq!(
            id_a,
            b["candidates"][0]["content"]["parts"][0]["functionCall"]["id"]
                .as_str()
                .unwrap()
        );

        // History pairing: call without id + response without id
        // (and one response with a wrong id/name) get paired.
        let mut body = json!({"contents":[
            {"role":"user","parts":[{"text":"cek browser"}]},
            {"role":"model","parts":[
                {"functionCall":{"name":"call_mcp_tool","args":{
                    "ServerName":"saisoe","ToolName":"browser_status","Arguments":{}}}}]},
            {"role":"user","parts":[
                {"functionResponse":{"name":"call_mcp_tool",
                 "response":{"ok":true,"tabs":[]}}}]},
            {"role":"model","parts":[
                {"functionCall":{"id":"real-1","name":"mcp_saisoe_browser_status","args":{}}}]},
            {"role":"user","parts":[
                {"functionResponse":{"id":"wrong-id","name":"mcp_saisoe_browser_status",
                 "response":{"error":{"type":"timeout","message":"secret detail"}}}}]}
        ]});
        // Summary as received: status + id state, no content.
        let summary = summarize_function_responses(&body, &declared);
        assert_eq!(
            summary,
            vec![
                "call_mcp_tool:ok:id_missing".to_string(),
                "mcp_saisoe_browser_status:error:timeout:id_mismatch".to_string(),
            ]
        );
        assert!(!summary.join(" ").contains("secret"));

        assert!(repair_function_call_ids(&mut body, &declared));
        let call_id = body["contents"][1]["parts"][0]["functionCall"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(call_id.starts_with("call_"));
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["id"],
            json!(call_id)
        );
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["name"],
            json!("mcp_saisoe_browser_status")
        );
        assert_eq!(
            body["contents"][4]["parts"][0]["functionResponse"]["id"],
            json!("real-1")
        );
        // Idempotent once paired.
        assert!(!repair_function_call_ids(&mut body, &declared));
        let summary = summarize_function_responses(&body, &declared);
        assert!(summary.iter().all(|s| s.ends_with("id_match")), "{summary:?}");
    }

    #[test]
    fn response_call_names_for_diagnostics() {
        let declared = vec![
            "mcp_saisoe_browser_status".to_string(),
            "call_mcp_tool".to_string(),
        ];
        // Native call, name repaired to the declared form.
        let body = json!({"candidates":[{"content":{"role":"model","parts":[
            {"functionCall":{"name":"BrowserStatus","args":{}}}]}}]});
        assert_eq!(
            gemini_response_call_names(body.to_string().as_bytes(), false, &declared),
            (vec!["mcp_saisoe_browser_status".to_string()], Vec::new())
        );
        // call_mcp_tool dispatch to saisoe with the eager name
        // declared (phone log v1.4.33): reported under the eager
        // name AGY will execute, dispatch kept as server/tool.
        let lazy = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"call_mcp_tool\",\"args\":{\"ServerName\":\"saisoe\",\"ToolName\":\"browser_status\"}}}]}}]}\n\n";
        assert_eq!(
            gemini_response_call_names(lazy.as_bytes(), true, &declared),
            (
                vec!["mcp_saisoe_browser_status".to_string()],
                vec!["saisoe/browser_status".to_string()]
            )
        );
        // Text-only reply: no names (has_function_call=false in log).
        let text = json!({"candidates":[{"content":{"role":"model","parts":[
            {"text":"Let me check now."}]}}]});
        assert_eq!(
            gemini_response_call_names(text.to_string().as_bytes(), false, &declared),
            (Vec::new(), Vec::new())
        );
    }
}
