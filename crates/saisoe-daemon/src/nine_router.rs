//! 9router preset: one base address + key + model/combo in Settings, injected
//! into every engine that can talk to it.
//!
//! The key itself is never written to an engine config file. Configs only
//! reference the `NINEROUTER_API_KEY` environment variable, which the daemon
//! puts in the environment of the engines that use the preset (and only
//! those). Config files are merged into whatever the user already has: other
//! providers and settings are preserved, and a file that cannot be parsed is
//! left untouched and reported instead of being overwritten.

use saisoe_core::nine_router::canonicalize_nine_router_root;
use saisoe_core::AgentKind;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const KEY_BASE_URL: &str = "NINEROUTER_BASE_URL";
pub const KEY_API_KEY: &str = "NINEROUTER_API_KEY";
pub const KEY_MODEL: &str = "NINEROUTER_MODEL";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NineRouterPreset {
    /// Canonical root: `scheme://host[:port][/prefix]`, no `/v1` suffix.
    pub root: String,
    pub api_key: String,
    /// Default model/combo name; may be empty until the user fills it in.
    pub model: String,
    /// Daemon fallback-proxy root (`<daemon_url>/proxy`) when the NVIDIA NIM
    /// backup is configured. Engines that speak Anthropic/OpenAI formats are
    /// pointed here instead of straight at 9router; AGY (Gemini format) is
    /// not proxied and always uses `root` directly.
    pub proxy_root: Option<String>,
    /// Daemon proxy root for Muse Code, set whenever the preset is active
    /// (even without the NVIDIA backup): Muse always goes through the proxy
    /// so its proprietary model catalog is served and the backup can apply.
    pub muse_proxy_root: Option<String>,
}

impl NineRouterPreset {
    /// Root engines should talk to: the daemon fallback proxy when the
    /// NVIDIA backup is on, otherwise 9router itself.
    pub fn effective_root(&self) -> &str {
        self.proxy_root.as_deref().unwrap_or(&self.root)
    }

    /// OpenAI-compatible base URL (`effective_root + /v1`).
    pub fn openai_base_url(&self) -> String {
        format!("{}/v1", self.effective_root())
    }

    /// The preset only drives engine environments once address and key are
    /// both present; a half-filled preset must not break OAuth logins.
    pub fn is_active(&self) -> bool {
        !self.root.is_empty() && !self.api_key.is_empty()
    }
}

/// Reads the preset from saved settings. `Ok(None)` when no address is saved,
/// `Err` when a saved address cannot be canonicalised.
pub fn preset_from_secrets(
    secrets: &HashMap<String, String>,
) -> Result<Option<NineRouterPreset>, String> {
    let raw_root = secrets
        .get(KEY_BASE_URL)
        .map(|s| s.trim())
        .unwrap_or_default();
    if raw_root.is_empty() {
        return Ok(None);
    }
    let root = canonicalize_nine_router_root(raw_root)?;
    Ok(Some(NineRouterPreset {
        root,
        api_key: secrets
            .get(KEY_API_KEY)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        model: secrets
            .get(KEY_MODEL)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        proxy_root: None,
        muse_proxy_root: None,
    }))
}

/// Environment the preset injects for one engine kind. Empty for engines the
/// preset does not apply to, so the 9router key never reaches them.
pub fn derived_env(kind: &AgentKind, preset: &NineRouterPreset) -> Vec<(String, String)> {
    if !preset.is_active() {
        return Vec::new();
    }
    match kind {
        AgentKind::ClaudeBridge => {
            let mut env = vec![
                ("ANTHROPIC_BASE_URL".into(), preset.effective_root().to_string()),
                ("ANTHROPIC_AUTH_TOKEN".into(), preset.api_key.clone()),
                // Cleared so Claude Code cannot fall back to a paid Anthropic key.
                ("ANTHROPIC_API_KEY".into(), String::new()),
            ];
            if !preset.model.is_empty() {
                env.push(("ANTHROPIC_MODEL".into(), preset.model.clone()));
                // Claude Code also asks for its tier aliases (e.g.
                // claude-sonnet-5) and a small/fast model; a 9router combo
                // does not know those names, so pin every tier to the combo.
                for alias in [
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                    "ANTHROPIC_SMALL_FAST_MODEL",
                ] {
                    env.push((alias.into(), preset.model.clone()));
                }
            }
            env
        }
        AgentKind::CodexCli => vec![
            (KEY_API_KEY.into(), preset.api_key.clone()),
            // The nine_router provider reads its key from NINEROUTER_API_KEY;
            // keep OpenAI keys out of the way so they cannot take over.
            ("OPENAI_API_KEY".into(), String::new()),
            ("CODEX_API_KEY".into(), String::new()),
        ],
        AgentKind::OpenCodeAcp
        | AgentKind::KiloCli
        | AgentKind::QwenCli
        | AgentKind::OpenClawCli
        | AgentKind::HermesCli => vec![(KEY_API_KEY.into(), preset.api_key.clone())],
        AgentKind::MuseCodeCli => {
            let mut env = vec![
                ("META_API_KEY".into(), preset.api_key.clone()),
                ("MUSE_NO_AUTO_UPDATE".into(), "1".into()),
            ];
            if let Some(proxy) = &preset.muse_proxy_root {
                env.push((
                    "SAISOE_MUSE_BASE_URL".into(),
                    format!("{}/v1", proxy.trim_end_matches('/')),
                ));
            }
            if !preset.model.is_empty() {
                env.push(("MUSE_MODEL".into(), preset.model.clone()));
            }
            env
        }
        AgentKind::AgyCli => vec![
            ("GOOGLE_GEMINI_BASE_URL".into(), preset.root.clone()),
            ("GEMINI_API_KEY".into(), preset.api_key.clone()),
        ],
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyResult {
    pub engine: String,
    pub ok: bool,
    pub detail: String,
}

fn result(engine: &str, outcome: Result<String, String>) -> ApplyResult {
    match outcome {
        Ok(detail) => ApplyResult {
            engine: engine.into(),
            ok: true,
            detail,
        },
        Err(detail) => ApplyResult {
            engine: engine.into(),
            ok: false,
            detail,
        },
    }
}

/// Writes (or, with `None`, removes) the preset's engine config entries under
/// `home`. Claude Code needs no config file: it is driven by environment.
pub fn apply_preset_configs(home: &Path, preset: Option<&NineRouterPreset>) -> Vec<ApplyResult> {
    vec![
        result("opencode", apply_opencode_like(home, preset, false)),
        result("kilo", apply_opencode_like(home, preset, true)),
        result("codex", apply_codex(home, preset)),
        result("qwen", apply_qwen(home, preset)),
        result("openclaw", apply_openclaw(home, preset)),
        result("hermes", apply_hermes(home, preset)),
        result("agy", apply_agy(home, preset)),
    ]
}

// ---- shared helpers ----

pub(crate) fn write_private_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("saisoe-tmp-{}", std::process::id()));
    std::fs::write(&tmp, content).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Strips `//` and `/* */` comments plus trailing commas from JSONC text,
/// respecting string literals. Data is preserved; comments are not.
fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
                i += 1;
            }
            '/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            '/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            ',' => {
                // Drop the comma when the next token closes an object/array.
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'}' || bytes[j] == b']') {
                    i += 1;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            _ => {
                // Push the full UTF-8 char, not a single byte.
                let ch_len = input[i..]
                    .chars()
                    .next()
                    .map(|ch| ch.len_utf8())
                    .unwrap_or(1);
                out.push_str(&input[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    out
}

/// Reads a JSON/JSONC config file as an object. A missing or empty file is an
/// empty object; an unparseable file is an error so callers never overwrite it.
pub(crate) fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let value: Value = serde_json::from_str(&strip_jsonc(&text)).map_err(|e| {
        format!(
            "{} is not valid JSON/JSONC ({e}); left untouched",
            path.display()
        )
    })?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(format!(
            "{} does not contain a JSON object; left untouched",
            path.display()
        )),
    }
}

pub(crate) fn write_json_object(path: &Path, map: &Map<String, Value>) -> Result<String, String> {
    let text =
        serde_json::to_string_pretty(&Value::Object(map.clone())).map_err(|e| e.to_string())?;
    write_private_file(path, &format!("{text}\n"))?;
    Ok(format!("written {}", path.display()))
}

pub(crate) fn object_entry<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = map.entry(key.to_string()).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    entry.as_object_mut().expect("object entry")
}

// ---- OpenCode / Kilo ----

fn opencode_provider(preset: &NineRouterPreset) -> Value {
    let mut models = Map::new();
    if !preset.model.is_empty() {
        models.insert(preset.model.clone(), json!({ "name": preset.model }));
    }
    json!({
        "npm": "@ai-sdk/openai-compatible",
        "name": "9router",
        "options": {
            "baseURL": preset.openai_base_url(),
            "apiKey": "{env:NINEROUTER_API_KEY}"
        },
        "models": Value::Object(models)
    })
}

fn apply_opencode_like(
    home: &Path,
    preset: Option<&NineRouterPreset>,
    kilo: bool,
) -> Result<String, String> {
    let dir = home
        .join(".config")
        .join(if kilo { "kilo" } else { "opencode" });
    let path: PathBuf = if kilo {
        dir.join("kilo.jsonc")
    } else if dir.join("opencode.jsonc").exists() {
        dir.join("opencode.jsonc")
    } else {
        dir.join("opencode.json")
    };
    let mut root = read_json_object(&path)?;
    match preset {
        Some(p) => {
            let providers = object_entry(&mut root, "provider");
            providers.insert("nine-router".into(), opencode_provider(p));
            if !p.model.is_empty() {
                root.insert("model".into(), json!(format!("nine-router/{}", p.model)));
            }
            write_json_object(&path, &root)
        }
        None => {
            let mut changed = false;
            if let Some(providers) = root.get_mut("provider").and_then(Value::as_object_mut) {
                changed |= providers.remove("nine-router").is_some();
            }
            if root
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("nine-router/"))
            {
                root.remove("model");
                changed = true;
            }
            if changed {
                write_json_object(&path, &root)
            } else {
                Ok("nothing to remove".into())
            }
        }
    }
}

// ---- Qwen ----

fn apply_qwen(home: &Path, preset: Option<&NineRouterPreset>) -> Result<String, String> {
    let path = home.join(".qwen/settings.json");
    let mut root = read_json_object(&path)?;
    match preset {
        Some(p) => {
            let providers = object_entry(&mut root, "modelProviders");
            let openai = providers
                .entry("openai".to_string())
                .or_insert_with(|| json!([]));
            if !openai.is_array() {
                *openai = json!([]);
            }
            let list = openai.as_array_mut().expect("array");
            list.retain(|e| {
                e.get("envKey").and_then(Value::as_str) != Some(KEY_API_KEY)
                    && !e
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.starts_with("9router"))
            });
            if !p.model.is_empty() {
                list.push(json!({
                    "id": p.model,
                    "name": format!("9router: {}", p.model),
                    "baseUrl": p.openai_base_url(),
                    "envKey": KEY_API_KEY
                }));
                let model = object_entry(&mut root, "model");
                model.insert("name".into(), json!(p.model));
            }
            root.insert("selectedType".into(), json!("openai"));
            let security = object_entry(&mut root, "security");
            let auth = object_entry(security, "auth");
            auth.insert("selectedType".into(), json!("openai"));
            write_json_object(&path, &root)
        }
        None => {
            let mut changed = false;
            if let Some(list) = root
                .get_mut("modelProviders")
                .and_then(|v| v.get_mut("openai"))
                .and_then(Value::as_array_mut)
            {
                let before = list.len();
                list.retain(|e| e.get("envKey").and_then(Value::as_str) != Some(KEY_API_KEY));
                changed |= list.len() != before;
            }
            if changed {
                write_json_object(&path, &root)
            } else {
                Ok("nothing to remove".into())
            }
        }
    }
}

// ---- OpenClaw ----

fn apply_openclaw(home: &Path, preset: Option<&NineRouterPreset>) -> Result<String, String> {
    let path = home.join(".openclaw/openclaw.json");
    let mut root = read_json_object(&path)?;
    match preset {
        Some(p) => {
            let models = object_entry(&mut root, "models");
            let providers = object_entry(models, "providers");
            let mut model_list = Vec::new();
            if !p.model.is_empty() {
                model_list.push(json!({ "id": p.model, "name": p.model }));
            }
            providers.insert(
                "nine-router".into(),
                json!({
                    "baseUrl": p.openai_base_url(),
                    "apiKey": "${NINEROUTER_API_KEY}",
                    "api": "openai-completions",
                    "models": model_list
                }),
            );
            if !p.model.is_empty() {
                let agents = object_entry(&mut root, "agents");
                let defaults = object_entry(agents, "defaults");
                let model = object_entry(defaults, "model");
                model.insert("primary".into(), json!(format!("nine-router/{}", p.model)));
            }
            write_json_object(&path, &root)
        }
        None => {
            let mut changed = false;
            if let Some(providers) = root
                .get_mut("models")
                .and_then(|v| v.get_mut("providers"))
                .and_then(Value::as_object_mut)
            {
                changed |= providers.remove("nine-router").is_some();
            }
            let primary_is_ours = root
                .get("agents")
                .and_then(|v| v.get("defaults"))
                .and_then(|v| v.get("model"))
                .and_then(|v| v.get("primary"))
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("nine-router/"));
            if primary_is_ours {
                if let Some(model) = root
                    .get_mut("agents")
                    .and_then(|v| v.get_mut("defaults"))
                    .and_then(|v| v.get_mut("model"))
                    .and_then(Value::as_object_mut)
                {
                    model.remove("primary");
                    changed = true;
                }
            }
            if changed {
                write_json_object(&path, &root)
            } else {
                Ok("nothing to remove".into())
            }
        }
    }
}

// ---- AGY ----
// Not yet proven end-to-end against a real 9router: AGY is pointed at the
// preset's Gemini-compatible endpoint with a custom model name. The Settings
// UI and README say so plainly.

fn apply_agy(home: &Path, preset: Option<&NineRouterPreset>) -> Result<String, String> {
    let path = home.join(".gemini/antigravity-cli/settings.json");
    let mut root = read_json_object(&path)?;
    match preset {
        Some(p) => {
            root.insert("modelProvider".into(), json!("gemini"));
            if !p.model.is_empty() {
                root.insert("model".into(), json!(format!("gemini-api://{}", p.model)));
            }
            write_json_object(&path, &root)
        }
        None => {
            let ours = root
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("gemini-api://"));
            if ours {
                root.remove("model");
                if root.get("modelProvider").and_then(Value::as_str) == Some("gemini") {
                    root.remove("modelProvider");
                }
                write_json_object(&path, &root)
            } else {
                Ok("nothing to remove".into())
            }
        }
    }
}

// ---- Codex (TOML, section-level merge) ----

pub(crate) fn toml_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_section_header(line: &str) -> bool {
    line.trim_start().starts_with('[')
}

pub(crate) fn normalized_header(line: &str) -> String {
    line.trim()
        .trim_matches(['[', ']'])
        .replace([' ', '"', '\''], "")
}

/// Splits TOML text into the top-level region and (header, body) sections.
pub(crate) fn split_toml(text: &str) -> (Vec<String>, Vec<(String, Vec<String>)>) {
    let mut top: Vec<String> = Vec::new();
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        if is_section_header(line) {
            sections.push((line.trim().to_string(), Vec::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push(line.to_string());
        } else {
            top.push(line.to_string());
        }
    }
    (top, sections)
}

pub(crate) fn join_toml(top: &[String], sections: &[(String, Vec<String>)]) -> String {
    let mut out = String::new();
    for line in top {
        out.push_str(line);
        out.push('\n');
    }
    for (header, body) in sections {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(header);
        out.push('\n');
        for line in body {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn toml_top_value<'a>(top: &'a [String], key: &str) -> Option<&'a str> {
    top.iter().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        if k.trim() == key {
            Some(v.trim().trim_matches('"'))
        } else {
            None
        }
    })
}

fn set_toml_top(top: &mut Vec<String>, key: &str, value: &str) {
    let rendered = format!("{key} = {}", toml_string(value));
    for line in top.iter_mut() {
        if let Some((k, _)) = line.split_once('=') {
            if k.trim() == key {
                *line = rendered;
                return;
            }
        }
    }
    // Keep leading comments at the top of the file.
    let insert_at = top
        .iter()
        .position(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .unwrap_or(top.len());
    top.insert(insert_at, rendered);
}

fn apply_codex(home: &Path, preset: Option<&NineRouterPreset>) -> Result<String, String> {
    let path = home.join(".codex/config.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let (mut top, mut sections) = split_toml(&existing);
    sections.retain(|(header, _)| normalized_header(header) != "model_providers.nine_router");
    match preset {
        Some(p) => {
            if !p.model.is_empty() {
                set_toml_top(&mut top, "model", &p.model);
            }
            set_toml_top(&mut top, "model_provider", "nine_router");
            sections.push((
                "[model_providers.nine_router]".into(),
                vec![
                    format!("name = {}", toml_string("9router")),
                    format!("base_url = {}", toml_string(&p.openai_base_url())),
                    format!("env_key = {}", toml_string(KEY_API_KEY)),
                    format!("wire_api = {}", toml_string("responses")),
                    "supports_websockets = false".into(),
                ],
            ));
            write_private_file(&path, &join_toml(&top, &sections))?;
            Ok(format!("written {}", path.display()))
        }
        None => {
            if toml_top_value(&top, "model_provider") == Some("nine_router") {
                top.retain(|line| {
                    let key = line.split('=').next().unwrap_or_default().trim();
                    key != "model_provider" && key != "model"
                });
            }
            if existing.is_empty() {
                return Ok("nothing to remove".into());
            }
            write_private_file(&path, &join_toml(&top, &sections))?;
            Ok(format!("written {}", path.display()))
        }
    }
}

// ---- Hermes (YAML, model-block merge) ----

pub(crate) fn yaml_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Finds the top-level `model:` block: (header index, end index exclusive).
fn hermes_model_block(lines: &[String]) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| {
        let t = l.trim_end();
        t == "model:" || t.starts_with("model: #")
    })?;
    let mut end = start + 1;
    while end < lines.len() {
        let line = &lines[end];
        if line.trim().is_empty() || line.starts_with([' ', '\t']) {
            end += 1;
        } else {
            break;
        }
    }
    Some((start, end))
}

fn apply_hermes(home: &Path, preset: Option<&NineRouterPreset>) -> Result<String, String> {
    let path = home.join(".hermes/config.yaml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if existing.lines().any(|l| {
        l.starts_with("model:")
            && l.trim() != "model:"
            && !l.trim_start_matches("model:").trim().starts_with('#')
    }) {
        return Err(format!(
            "{} has an inline model value; left untouched",
            path.display()
        ));
    }
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let ours = ["default", "provider", "base_url", "key_env", "api_key"];
    match preset {
        Some(p) => {
            let mut block: Vec<String> = Vec::new();
            if !p.model.is_empty() {
                block.push(format!("  default: {}", yaml_string(&p.model)));
            }
            block.push("  provider: 'custom'".into());
            block.push(format!("  base_url: {}", yaml_string(&p.openai_base_url())));
            block.push(format!("  key_env: {}", yaml_string(KEY_API_KEY)));
            match hermes_model_block(&lines) {
                Some((start, end)) => {
                    let preserved: Vec<String> = lines[start + 1..end]
                        .iter()
                        .filter(|l| {
                            let key = l.trim().split(':').next().unwrap_or_default().trim();
                            !ours.contains(&key)
                        })
                        .cloned()
                        .collect();
                    let mut replacement = vec!["model:".to_string()];
                    replacement.extend(block);
                    replacement.extend(preserved);
                    lines.splice(start..end, replacement);
                }
                None => {
                    if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
                        lines.push(String::new());
                    }
                    lines.push("model:".into());
                    lines.extend(block);
                }
            }
            write_private_file(&path, &format!("{}\n", lines.join("\n")))?;
            Ok(format!("written {}", path.display()))
        }
        None => {
            let Some((start, end)) = hermes_model_block(&lines) else {
                return Ok("nothing to remove".into());
            };
            let is_ours = lines[start + 1..end]
                .iter()
                .any(|l| l.trim().starts_with("key_env:") && l.contains(KEY_API_KEY));
            if !is_ours {
                return Ok("nothing to remove".into());
            }
            let preserved: Vec<String> = lines[start + 1..end]
                .iter()
                .filter(|l| {
                    let key = l.trim().split(':').next().unwrap_or_default().trim();
                    !ours.contains(&key) && !l.trim().is_empty()
                })
                .cloned()
                .collect();
            if preserved.is_empty() {
                lines.splice(start..end, []);
            } else {
                let mut replacement = vec!["model:".to_string()];
                replacement.extend(preserved);
                lines.splice(start..end, replacement);
            }
            write_private_file(&path, &format!("{}\n", lines.join("\n")))?;
            Ok(format!("written {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset() -> NineRouterPreset {
        NineRouterPreset {
            root: "http://127.0.0.1:20128".into(),
            api_key: "test-key-not-real".into(),
            model: "my-combo".into(),
            proxy_root: None,
            muse_proxy_root: None,
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn derived_env_is_scoped_per_engine() {
        let p = preset();
        let claude = derived_env(&AgentKind::ClaudeBridge, &p);
        assert!(claude.contains(&("ANTHROPIC_BASE_URL".into(), "http://127.0.0.1:20128".into())));
        assert!(claude.contains(&("ANTHROPIC_AUTH_TOKEN".into(), "test-key-not-real".into())));
        assert!(claude.contains(&("ANTHROPIC_API_KEY".into(), String::new())));
        assert!(claude.contains(&("ANTHROPIC_MODEL".into(), "my-combo".into())));
        for alias in [
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "ANTHROPIC_SMALL_FAST_MODEL",
        ] {
            assert!(
                claude.contains(&(alias.into(), "my-combo".into())),
                "missing {alias}"
            );
        }
        // With the NVIDIA backup proxy on, Claude/Codex configs go through
        // the daemon proxy while AGY stays on 9router directly.
        let mut proxied = p.clone();
        proxied.proxy_root = Some("http://127.0.0.1:45207/proxy".into());
        let claude = derived_env(&AgentKind::ClaudeBridge, &proxied);
        assert!(claude.contains(&(
            "ANTHROPIC_BASE_URL".into(),
            "http://127.0.0.1:45207/proxy".into()
        )));
        assert_eq!(
            proxied.openai_base_url(),
            "http://127.0.0.1:45207/proxy/v1"
        );
        let mut muse_preset = p.clone();
        muse_preset.muse_proxy_root = Some("http://127.0.0.1:45207/proxy".into());
        let muse = derived_env(&AgentKind::MuseCodeCli, &muse_preset);
        assert!(muse.contains(&("META_API_KEY".into(), "test-key-not-real".into())));
        assert!(muse.contains(&("MUSE_MODEL".into(), "my-combo".into())));
        assert!(muse.contains(&(
            "SAISOE_MUSE_BASE_URL".into(),
            "http://127.0.0.1:45207/proxy/v1".into()
        )));
        let agy = derived_env(&AgentKind::AgyCli, &proxied);
        assert!(agy.contains(&(
            "GOOGLE_GEMINI_BASE_URL".into(),
            "http://127.0.0.1:20128".into()
        )));

        let agy = derived_env(&AgentKind::AgyCli, &p);
        assert!(agy.contains(&(
            "GOOGLE_GEMINI_BASE_URL".into(),
            "http://127.0.0.1:20128".into()
        )));
        assert!(agy.contains(&("GEMINI_API_KEY".into(), "test-key-not-real".into())));

        for kind in [
            AgentKind::KimiCli,
            AgentKind::MiniMaxCli,
            AgentKind::DeepSeekCli,
            AgentKind::ZCodeCli,
            AgentKind::GenericAcp,
            AgentKind::DirectLlm,
            AgentKind::PtyTerminal,
        ] {
            assert!(
                derived_env(&kind, &p).is_empty(),
                "{kind:?} must not get the 9router key"
            );
        }

        let inactive = NineRouterPreset {
            api_key: String::new(),
            ..preset()
        };
        assert!(derived_env(&AgentKind::ClaudeBridge, &inactive).is_empty());
    }

    #[test]
    fn apply_writes_all_engine_configs_without_the_key() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let results = apply_preset_configs(home, Some(&preset()));
        assert!(results.iter().all(|r| r.ok), "{results:?}");

        let opencode: Value =
            serde_json::from_str(&read(&home.join(".config/opencode/opencode.json"))).unwrap();
        assert_eq!(opencode["model"], "nine-router/my-combo");
        assert_eq!(
            opencode["provider"]["nine-router"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(
            opencode["provider"]["nine-router"]["options"]["baseURL"],
            "http://127.0.0.1:20128/v1"
        );
        assert_eq!(
            opencode["provider"]["nine-router"]["options"]["apiKey"],
            "{env:NINEROUTER_API_KEY}"
        );

        let kilo = read(&home.join(".config/kilo/kilo.jsonc"));
        assert!(kilo.contains("nine-router/my-combo"));

        let codex = read(&home.join(".codex/config.toml"));
        assert!(codex.contains("[model_providers.nine_router]"));
        assert!(codex.contains("base_url = \"http://127.0.0.1:20128/v1\""));
        assert!(codex.contains("wire_api = \"responses\""));
        assert!(codex.contains("supports_websockets = false"));
        assert!(codex.contains("env_key = \"NINEROUTER_API_KEY\""));
        assert!(codex.contains("model_provider = \"nine_router\""));
        assert!(!codex.contains("model_providers.openai"));

        let qwen: Value = serde_json::from_str(&read(&home.join(".qwen/settings.json"))).unwrap();
        assert_eq!(qwen["selectedType"], "openai");
        assert_eq!(
            qwen["modelProviders"]["openai"][0]["baseUrl"],
            "http://127.0.0.1:20128/v1"
        );
        assert_eq!(
            qwen["modelProviders"]["openai"][0]["envKey"],
            "NINEROUTER_API_KEY"
        );
        assert_eq!(qwen["model"]["name"], "my-combo");

        let openclaw: Value =
            serde_json::from_str(&read(&home.join(".openclaw/openclaw.json"))).unwrap();
        assert_eq!(
            openclaw["models"]["providers"]["nine-router"]["api"],
            "openai-completions"
        );
        assert_eq!(
            openclaw["models"]["providers"]["nine-router"]["apiKey"],
            "${NINEROUTER_API_KEY}"
        );
        assert_eq!(
            openclaw["agents"]["defaults"]["model"]["primary"],
            "nine-router/my-combo"
        );

        let hermes = read(&home.join(".hermes/config.yaml"));
        assert!(hermes.contains("provider: 'custom'"));
        assert!(hermes.contains("base_url: 'http://127.0.0.1:20128/v1'"));
        assert!(hermes.contains("key_env: 'NINEROUTER_API_KEY'"));
        assert!(hermes.contains("default: 'my-combo'"));

        let agy: Value =
            serde_json::from_str(&read(&home.join(".gemini/antigravity-cli/settings.json")))
                .unwrap();
        assert_eq!(agy["modelProvider"], "gemini");
        assert_eq!(agy["model"], "gemini-api://my-combo");

        // The key itself must not land in any config file.
        for rel in [
            ".config/opencode/opencode.json",
            ".config/kilo/kilo.jsonc",
            ".codex/config.toml",
            ".qwen/settings.json",
            ".openclaw/openclaw.json",
            ".hermes/config.yaml",
            ".gemini/antigravity-cli/settings.json",
        ] {
            assert!(
                !read(&home.join(rel)).contains("test-key-not-real"),
                "{rel} leaks the key"
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(home.join(".codex/config.toml"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn apply_merges_with_existing_configs_and_clear_preserves_them() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            "{\n  // my providers\n  \"provider\": { \"mine\": { \"npm\": \"x\" } },\n  \"theme\": \"dark\",\n}\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "# mine\nmodel = \"gpt-x\"\napproval_policy = \"on-request\"\n\n[profiles.work]\nmodel = \"gpt-y\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".hermes")).unwrap();
        std::fs::write(
            home.join(".hermes/config.yaml"),
            "model:\n  default: 'old'\n  temperature: 0.5\nterminal:\n  backend: local\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".qwen")).unwrap();
        std::fs::write(
            home.join(".qwen/settings.json"),
            r#"{"modelProviders":{"openai":[{"id":"other","name":"Other","baseUrl":"https://x/v1","envKey":"OTHER_KEY"}]},"ui":{"theme":"dark"}}"#,
        )
        .unwrap();

        let results = apply_preset_configs(home, Some(&preset()));
        assert!(results.iter().all(|r| r.ok), "{results:?}");

        let opencode: Value =
            serde_json::from_str(&read(&home.join(".config/opencode/opencode.jsonc"))).unwrap();
        assert_eq!(opencode["provider"]["mine"]["npm"], "x");
        assert_eq!(opencode["theme"], "dark");
        assert!(opencode["provider"]["nine-router"].is_object());

        let codex = read(&home.join(".codex/config.toml"));
        assert!(codex.contains("approval_policy = \"on-request\""));
        assert!(codex.contains("[profiles.work]"));
        assert!(
            codex.contains("model = \"gpt-y\""),
            "profile model preserved: {codex}"
        );
        assert!(codex.contains("model = \"my-combo\""));

        let hermes = read(&home.join(".hermes/config.yaml"));
        assert!(hermes.contains("temperature: 0.5"));
        assert!(hermes.contains("backend: local"));
        assert!(hermes.contains("default: 'my-combo'"));
        assert!(!hermes.contains("'old'"));

        let qwen: Value = serde_json::from_str(&read(&home.join(".qwen/settings.json"))).unwrap();
        assert_eq!(
            qwen["modelProviders"]["openai"].as_array().unwrap().len(),
            2
        );
        assert_eq!(qwen["ui"]["theme"], "dark");

        // Clearing removes only our entries.
        let results = apply_preset_configs(home, None);
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        let opencode: Value =
            serde_json::from_str(&read(&home.join(".config/opencode/opencode.jsonc"))).unwrap();
        assert_eq!(opencode["provider"]["mine"]["npm"], "x");
        assert!(opencode["provider"].get("nine-router").is_none());
        assert!(opencode.get("model").is_none());
        let codex = read(&home.join(".codex/config.toml"));
        assert!(!codex.contains("nine_router"), "{codex}");
        assert!(codex.contains("[profiles.work]"));
        let hermes = read(&home.join(".hermes/config.yaml"));
        assert!(hermes.contains("temperature: 0.5"));
        assert!(!hermes.contains("NINEROUTER"), "{hermes}");
        let qwen: Value = serde_json::from_str(&read(&home.join(".qwen/settings.json"))).unwrap();
        assert_eq!(
            qwen["modelProviders"]["openai"].as_array().unwrap().len(),
            1
        );
        assert_eq!(qwen["modelProviders"]["openai"][0]["id"], "other");
    }

    #[test]
    fn unparseable_config_is_left_untouched_and_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".openclaw")).unwrap();
        std::fs::write(home.join(".openclaw/openclaw.json"), "{not json").unwrap();
        let results = apply_preset_configs(home, Some(&preset()));
        let openclaw = results.iter().find(|r| r.engine == "openclaw").unwrap();
        assert!(!openclaw.ok);
        assert_eq!(read(&home.join(".openclaw/openclaw.json")), "{not json");
        assert!(results
            .iter()
            .filter(|r| r.engine != "openclaw")
            .all(|r| r.ok));
    }

    #[test]
    fn preset_from_secrets_canonicalises_and_validates() {
        let mut secrets = HashMap::new();
        assert!(preset_from_secrets(&secrets).unwrap().is_none());
        secrets.insert(KEY_BASE_URL.into(), "127.0.0.1:20128/v1".into());
        secrets.insert(KEY_API_KEY.into(), "k".into());
        secrets.insert(KEY_MODEL.into(), "combo".into());
        let p = preset_from_secrets(&secrets).unwrap().unwrap();
        assert_eq!(p.root, "http://127.0.0.1:20128");
        assert!(p.is_active());
        secrets.insert(
            KEY_BASE_URL.into(),
            "http://127.0.0.1:20128/v1/models".into(),
        );
        assert!(preset_from_secrets(&secrets).is_err());
    }
}
