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

use crate::state::AppState;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const KEY_NVIDIA_API_KEYS: &str = "NVIDIA_API_KEYS";
pub const KEY_NVIDIA_MODEL: &str = "NVIDIA_MODEL";
pub const NVIDIA_BASE_URL: &str = "https://integrate.api.nvidia.com/v1";
const KEY_COOLDOWN: Duration = Duration::from_secs(60);
const PRIMARY_TIMEOUT: Duration = Duration::from_secs(120);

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
        || (mode != "nine" && secret_eq(&presented, "offline"));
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
                api_key: "offline".into(),
                model: offline_model.clone(),
                proxy_root: None,
                agy_proxy_root: None,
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
    Ok(ProxyContext {
        preset,
        nvidia: nvidia_from_secrets(&secrets).filter(|n| n.is_active()),
        mode,
        offline_model,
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
}

fn translated_stream_response(
    resp: reqwest::Response,
    format: ProxyFormat,
    request_model: &str,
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


/// One attempt against the local llama-server (OpenAI Chat Completions),
/// translating Anthropic/Responses formats like the NVIDIA fallback.
/// Err(()) means retryable failure (connect/timeout/429/5xx) so combo
/// routing can fall through to the next upstream.
async fn offline_attempt(
    ctx: &ProxyContext,
    format: ProxyFormat,
    body: &Value,
    want_stream: bool,
) -> Result<Response, ()> {
    if ctx.offline_model.is_empty() {
        return Err(());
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
    let sent = tokio::time::timeout(
        PRIMARY_TIMEOUT,
        client
            .post(format!(
                "http://127.0.0.1:{}/v1/chat/completions",
                crate::offline::OFFLINE_PORT
            ))
            .bearer_auth("offline")
            .header(header::CONTENT_TYPE, "application/json")
            .json(&chat_body)
            .send(),
    )
    .await;
    let resp = match sent {
        Ok(Ok(resp)) => resp,
        _ => return Err(()),
    };
    let status = resp.status().as_u16();
    if status == 429 || status >= 500 {
        let _ = resp.bytes().await;
        return Err(());
    }
    if !resp.status().is_success() {
        return Ok(passthrough_response(resp));
    }
    if want_stream {
        return Ok(translated_stream_response(resp, format, &request_model));
    }
    match resp.json::<Value>().await {
        Ok(chat) => Ok(Json(from_chat_response(format, &chat, &request_model)).into_response()),
        Err(_) => Err(()),
    }
}

/// One attempt against 9router in the client's own format.
/// Err(()) = retryable (connect/timeout/429/5xx).
async fn nine_router_attempt(
    ctx: &ProxyContext,
    headers: &HeaderMap,
    format: ProxyFormat,
    body: &Bytes,
) -> Result<Response, ()> {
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
                let _ = resp.bytes().await;
                Err(())
            } else {
                Ok(passthrough_response(resp))
            }
        }
        _ => Err(()),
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
    // (9router first) | combo_offline (offline first). NVIDIA backup,
    // when configured, stays the last resort in every mode.
    let offline_first = ctx.mode == "offline" || ctx.mode == "combo_offline";
    let nine_first = ctx.mode == "nine" || ctx.mode == "combo";
    if offline_first {
        if let Ok(resp) = offline_attempt(&ctx, format, &parsed, want_stream).await {
            return resp;
        }
        if ctx.mode == "offline" {
            if ctx.nvidia.is_some() {
                return nvidia_fallback(&state, &ctx, format, &parsed, want_stream).await;
            }
            return error_response(
                format,
                StatusCode::BAD_GATEWAY,
                "offline GGUF server is not running (Settings -> Models -> Offline: Start)",
            );
        }
    }
    if nine_first || ctx.mode == "combo_offline" {
        if let Ok(resp) = nine_router_attempt(&ctx, &headers, format, &body).await {
            return resp;
        }
    }
    if ctx.mode == "combo" {
        if let Ok(resp) = offline_attempt(&ctx, format, &parsed, want_stream).await {
            return resp;
        }
    }
    if ctx.nvidia.is_some() {
        return nvidia_fallback(&state, &ctx, format, &parsed, want_stream).await;
    }
    error_response(
        format,
        StatusCode::BAD_GATEWAY,
        match ctx.mode.as_str() {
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
                match part
                    .get("text")
                    .and_then(Value::as_str)
                    .and_then(|t| dsml_to_function_calls(t, declared))
                {
                    Some((prefix, calls)) => {
                        changed = true;
                        if !prefix.is_empty() {
                            out.push(json!({"text": prefix}));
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

struct GeminiDsmlState {
    stream:
        std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    buffer: String,
    pending: VecDeque<String>,
    held_text: String,
    holding: bool,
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
            if !has_call {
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
            self.last_event = Some(event);
            return;
        }
        transform_gemini_dsml(&mut event, &self.declared);
        self.emitted_text.push_str(&text);
        self.pending.push_back(format!("data: {event}\n\n"));
    }

    fn finish(&mut self) {
        if !self.holding {
            return;
        }
        self.holding = false;
        let mut event = self.last_event.take().unwrap_or_else(|| json!({}));
        if let Some((prefix, calls)) = dsml_to_function_calls(&self.held_text, &self.declared) {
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
        self.pending.push_back(format!("data: {event}\n\n"));
    }
}

fn gemini_dsml_stream_response(resp: reqwest::Response, declared: Vec<String>) -> Response {
    let state = GeminiDsmlState {
        stream: Box::pin(resp.bytes_stream()),
        buffer: String::new(),
        pending: VecDeque::new(),
        held_text: String::new(),
        holding: false,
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

pub fn should_retry_intention(guard: bool, has_call: bool, text: &str, declared: &[String], attempt: usize) -> bool {
    guard && !has_call && attempt < 2 && is_intent_only_text(text, declared)
}

/// Retry request: original conversation + the stalled intention as
/// the model turn + a firm user instruction. `toolConfig` mode ANY
/// forces a function call in Gemini format; callers fall back to
/// the same body without it if the upstream rejects it.
pub fn build_intention_retry_body(orig: &Value, intent_text: &str, with_tool_config: bool) -> Value {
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
    let out: String = state.pending.into_iter().collect();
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
    let resp = tokio::time::timeout(PRIMARY_TIMEOUT, req.send()).await.ok()?.ok()?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let is_sse = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream"));
    let bytes = tokio::time::timeout(PRIMARY_TIMEOUT, resp.bytes()).await.ok()?.ok()?;
    Some((status, is_sse, bytes))
}

fn gemini_buffered_response(status: StatusCode, is_sse: bool, bytes: Bytes, declared: &[String]) -> Response {
    if is_sse {
        let body = transform_sse_bytes(&bytes, declared);
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(body))
            .unwrap_or_else(|_| error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error"))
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
            .unwrap_or_else(|_| error_response(ProxyFormat::Chat, StatusCode::BAD_GATEWAY, "proxy error"))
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

/// AGY Gemini request answered by the offline llama-server.
/// Err(()) = retryable failure for combo fallthrough.
async fn offline_gemini_attempt(
    ctx: &ProxyContext,
    req_value: &Value,
    want_sse: bool,
) -> Result<Response, ()> {
    if ctx.offline_model.is_empty() {
        return Err(());
    }
    let chat_body = gemini_to_chat(req_value, &ctx.offline_model);
    let client = http_client();
    let sent = tokio::time::timeout(
        PRIMARY_TIMEOUT,
        client
            .post(format!(
                "http://127.0.0.1:{}/v1/chat/completions",
                crate::offline::OFFLINE_PORT
            ))
            .bearer_auth("offline")
            .header(header::CONTENT_TYPE, "application/json")
            .json(&chat_body)
            .send(),
    )
    .await;
    let resp = match sent {
        Ok(Ok(resp)) if resp.status().is_success() => resp,
        _ => return Err(()),
    };
    let chat: Value = resp.json().await.map_err(|_| ())?;
    let gemini = chat_to_gemini(&chat);
    if want_sse {
        let body = format!("data: {gemini}\n\n");
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(body))
            .map_err(|_| ())?)
    } else {
        Ok(Json(gemini).into_response())
    }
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
    let path = rewrite_gemini_model_path(&rest, &ctx.preset.model);
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let url = format!("{}/v1beta/{}{}", ctx.preset.root, path, query);
    let client = http_client();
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
                    gemini_dsml_stream_response(resp, declared)
                } else if resp.status().is_success() {
                    let status = StatusCode::from_u16(resp.status().as_u16())
                        .unwrap_or(StatusCode::BAD_GATEWAY);
                    match resp.bytes().await {
                        Ok(bytes) => gemini_buffered_response(status, false, bytes, &declared),
                        Err(_) => error_response(
                            ProxyFormat::Chat,
                            StatusCode::BAD_GATEWAY,
                            "could not read 9router reply (AGY Gemini route)",
                        ),
                    }
                } else {
                    passthrough_response(resp)
                }
            }
            Ok(Err(_)) | Err(_) => error_response(
                ProxyFormat::Chat,
                StatusCode::BAD_GATEWAY,
                "could not reach 9router (AGY Gemini route)",
            ),
        };
    }
    // Guarded action request: buffer so an intention-only stall can
    // be retried before AGY ever sees it (v1.4.31).
    let Some((mut status, mut is_sse, mut bytes)) =
        fetch_gemini(&client, &url, &ctx.preset.api_key, body.to_vec()).await
    else {
        return error_response(
            ProxyFormat::Chat,
            StatusCode::BAD_GATEWAY,
            "could not reach 9router (AGY Gemini route)",
        );
    };
    if !status.is_success() {
        return gemini_buffered_response(status, is_sse, bytes, &declared);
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
    gemini_buffered_response(status, is_sse, bytes, &declared)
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
    let req_value: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let want_sse = rest.contains("streamGenerateContent")
        || uri.query().is_some_and(|q| q.contains("alt=sse"));
    if ctx.mode == "offline" || ctx.mode == "combo_offline" {
        if let Ok(resp) = offline_gemini_attempt(&ctx, &req_value, want_sse).await {
            return resp;
        }
        if ctx.mode == "offline" {
            return error_response(
                ProxyFormat::Chat,
                StatusCode::BAD_GATEWAY,
                "offline GGUF server is not running (Settings -> Models -> Offline: Start)",
            );
        }
    }
    let resp = proxy_gemini_primary(state, axum::extract::Path(rest), uri, headers, body).await;
    if ctx.mode == "combo"
        && (resp.status().as_u16() == 429 || resp.status().as_u16() >= 500)
    {
        if let Ok(offline_resp) = offline_gemini_attempt(&ctx, &req_value, want_sse).await {
            return offline_resp;
        }
    }
    resp
}

/// `GET /proxy/v1beta/models`: the combo as a Gemini model list, so AGY
/// model discovery sees the preset instead of only built-in labels.
pub async fn proxy_gemini_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let ctx = match proxy_context(&state, &headers).await {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let mut models = Vec::new();
    if !ctx.preset.model.trim().is_empty() {
        models.push(json!({
            "name": format!("models/{}", ctx.preset.model),
            "displayName": format!("9router ({})", ctx.preset.model),
            "supportedGenerationMethods": ["generateContent", "streamGenerateContent", "countTokens"]
        }));
    }
    Json(json!({ "models": models })).into_response()
}

/// Model catalog served locally at `/proxy/v1/models`: the configured
/// 9router combo plus the NVIDIA backup model. Context/output limits
/// are conservative defaults, not provider data.
pub fn model_catalog(preset_model: &str, nvidia_model: Option<&str>) -> Value {
    fn entry(id: &str, owned_by: &str) -> Value {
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
            "contextWindow": 200000,
            "maxCompletionTokens": 32000,
            "limit": { "context": 200000, "output": 32000 }
        })
    }
    let mut data = Vec::new();
    if !preset_model.trim().is_empty() {
        data.push(entry(preset_model, "9router"));
    }
    if let Some(model) = nvidia_model.filter(|m| !m.trim().is_empty()) {
        if model != preset_model {
            data.push(entry(model, "nvidia"));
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
        &ctx.preset.model,
        ctx.nvidia.as_ref().map(|n| n.model.as_str()),
    ))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(chat["messages"][2]["tool_calls"][0]["function"]["name"], json!("mcp_saisoe_browser_status"));
        assert_eq!(chat["messages"][3]["role"], json!("tool"));
        assert_eq!(chat["tools"][0]["function"]["name"], json!("mcp_saisoe_browser_status"));
        let reply = json!({"choices": [{"message": {"content": "siap", "tool_calls": [
            {"id": "c2", "type": "function", "function": {"name": "mcp_saisoe_browser_open", "arguments": "{\"url\":\"https://example.com\"}"}}
        ]}}], "usage": {"prompt_tokens": 3, "completion_tokens": 5}});
        let gemini = chat_to_gemini(&reply);
        let parts = &gemini["candidates"][0]["content"]["parts"];
        assert_eq!(parts[0]["text"], json!("siap"));
        assert_eq!(parts[1]["functionCall"]["name"], json!("mcp_saisoe_browser_open"));
        assert_eq!(parts[1]["functionCall"]["args"]["url"], json!("https://example.com"));
    }

    #[test]
    fn model_catalog_lists_combo_and_backup() {
        let catalog = model_catalog("Buddy", Some("nvidia/model-x"));
        let data = catalog["data"].as_array().unwrap();
        assert_eq!(data.len(), 2);
        assert_eq!(catalog["default_model_id"], json!("Buddy"));
        for entry in data {
            assert_eq!(entry["limit"]["context"], json!(200000));
            assert_eq!(entry["limit"]["output"], json!(32000));
        }
        let solo = model_catalog("Buddy", None);
        assert_eq!(solo["data"].as_array().unwrap().len(), 1);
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
        let declared = vec!["mcp_saisoe_browser_status".to_string(), "mcp_saisoe_browser_open".to_string()];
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
        assert!(out3.contains("functionCall") && out3.contains("mcp_saisoe_browser_status"), "{out3}");
    }
}
