//! Agent browser hub: commands from saisoe-ctl MCP tools are queued here,
//! the Android BrowserActivity (separate WebView profile) polls and
//! executes them, and results resolve the waiting command.
//!
//! URL policy: http/https only. The daemon's own loopback address
//! (127.0.0.1/localhost/::1 on the daemon port) is refused so a page can
//! never reach the daemon API through the browser; other loopback ports
//! are allowed so agents can preview a project's local dev server.
//! file:// and every other scheme are refused. Downloads are never
//! started (the activity has no download listener action).

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::sync::oneshot;

pub const DAEMON_PORT: u16 = 45207;
pub const MAX_TEXT_CHARS: usize = 100_000;
pub const MAX_SCREENSHOT_BYTES: usize = 8 * 1024 * 1024;
pub const COMMAND_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize)]
pub struct BrowserCommand {
    pub id: String,
    pub action: String,
    pub args: Value,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct BrowserStatus {
    pub open: bool,
    /// Page still alive in its WebView but the window is minimized
    /// (user went back to the main app without Stop).
    pub minimized: bool,
    pub url: String,
    pub title: String,
    pub last_action: String,
    pub pending: usize,
    /// Open tabs as last reported by the activity
    /// ({index, active, url, title}); empty until first command.
    pub tabs: Vec<Value>,
    pub active_tab: usize,
}

#[derive(Default)]
pub struct BrowserHub {
    queue: Mutex<VecDeque<BrowserCommand>>,
    waiters: Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
    status: Mutex<BrowserStatus>,
    seq: Mutex<u64>,
}

impl BrowserHub {
    pub fn enqueue(&self, action: &str, args: Value) -> (String, oneshot::Receiver<Result<Value, String>>) {
        let id = {
            let mut seq = self.seq.lock().unwrap();
            *seq += 1;
            format!("br-{}", *seq)
        };
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().unwrap().insert(id.clone(), tx);
        self.queue.lock().unwrap().push_back(BrowserCommand {
            id: id.clone(),
            action: action.to_string(),
            args,
        });
        {
            let mut st = self.status.lock().unwrap();
            st.last_action = action.to_string();
            if action == "open" {
                st.open = true;
            }
        }
        (id, rx)
    }

    pub fn next(&self) -> Option<BrowserCommand> {
        self.queue.lock().unwrap().pop_front()
    }

    pub fn resolve(&self, id: &str, result: Result<Value, String>) {
        if let Ok(v) = &result {
            let mut st = self.status.lock().unwrap();
            if let Some(url) = v.get("url").and_then(Value::as_str) {
                st.url = url.to_string();
            }
            if let Some(title) = v.get("title").and_then(Value::as_str) {
                st.title = title.to_string();
            }
            if let Some(tabs) = v.get("tabs").and_then(Value::as_array) {
                st.tabs = tabs.clone();
            }
            if let Some(active) = v.get("active_tab").and_then(Value::as_u64) {
                st.active_tab = active as usize;
            }
            if v.get("closed").and_then(Value::as_bool) == Some(true) {
                st.open = false;
                st.minimized = false;
                st.url.clear();
                st.title.clear();
                st.tabs.clear();
                st.active_tab = 0;
            } else if !st.url.is_empty() {
                st.open = true;
            }
        }
        if let Some(tx) = self.waiters.lock().unwrap().remove(id) {
            let _ = tx.send(result);
        }
    }

    pub fn forget(&self, id: &str) {
        self.waiters.lock().unwrap().remove(id);
        self.queue.lock().unwrap().retain(|c| c.id != id);
    }

    /// User pressed Stop: fail everything queued/waiting, mark closed.
    /// The activity also receives a close command via the queue head.
    pub fn stop_all(&self) {
        let waiters: Vec<_> = self.waiters.lock().unwrap().drain().collect();
        for (_, tx) in waiters {
            let _ = tx.send(Err("browser stopped by user".to_string()));
        }
        let mut q = self.queue.lock().unwrap();
        q.clear();
        q.push_back(BrowserCommand {
            id: "br-stop".to_string(),
            action: "close".to_string(),
            args: json!({}),
        });
        let mut st = self.status.lock().unwrap();
        st.open = false;
        st.minimized = false;
        st.last_action = "stop".to_string();
    }

    pub fn status(&self) -> BrowserStatus {
        let mut st = self.status.lock().unwrap().clone();
        st.pending = self.queue.lock().unwrap().len();
        st
    }

    /// Activity reports foreground/background. Minimizing keeps the page
    /// (and session/cookies) alive; only Stop/close ends it.
    pub fn set_minimized(&self, minimized: bool) {
        let mut st = self.status.lock().unwrap();
        if st.open {
            st.minimized = minimized;
            st.last_action = if minimized { "minimize" } else { "reopen" }.to_string();
        }
    }

    pub fn set_open(&self, open: bool, url: &str, title: &str) {
        let mut st = self.status.lock().unwrap();
        st.open = open;
        if !url.is_empty() {
            st.url = url.to_string();
        }
        if !title.is_empty() {
            st.title = title.to_string();
        }
        if !open {
            st.minimized = false;
            st.url.clear();
            st.title.clear();
        }
    }
}

/// Validates a browser_open target. See module docs for the policy.
pub fn validate_browser_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "browser URL must start with http:// or https://".to_string())?;
    if scheme != "http" && scheme != "https" {
        return Err(format!("browser only opens http/https URLs, not {scheme}://"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("browser URL has no host".to_string());
    }
    if authority.contains('@') {
        return Err("browser URL must not contain credentials".to_string());
    }
    let (host, port) = parse_authority(authority);
    let host_l = host.to_ascii_lowercase();
    if host_l == "0.0.0.0" || host_l == "[::]" {
        return Err("browser URL host is not allowed".to_string());
    }
    let loopback = matches!(host_l.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1");
    let effective_port = port.unwrap_or(if scheme == "https" { 443 } else { 80 });
    if loopback && effective_port == DAEMON_PORT {
        return Err(
            "browser cannot open the SaIsoE daemon address; use another port for dev previews"
                .to_string(),
        );
    }
    Ok(url.to_string())
}

fn parse_authority(authority: &str) -> (&str, Option<u16>) {
    if let Some(end) = authority.find(']') {
        let host = &authority[..=end];
        let port = authority[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok());
        return (host, port);
    }
    match authority.rsplit_once(':') {
        Some((host, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (host, p.parse().ok())
        }
        _ => (authority, None),
    }
}

pub const BROWSER_ACTIONS: &[&str] = &[
    "open", "text", "snapshot", "click", "type", "screenshot", "eval", "close", "status",
];

pub fn validate_action(action: &str, args: &Value) -> Result<Value, String> {
    if !BROWSER_ACTIONS.contains(&action) {
        return Err(format!("unknown browser action {action}"));
    }
    let mut args = args.clone();
    match action {
        "open" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or("browser_open needs a url")?;
            let url = validate_browser_url(url)?;
            args["url"] = json!(url);
        }
        "click" => {
            let has = ["selector", "text"]
                .iter()
                .any(|k| args.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty()));
            if !has {
                return Err("browser_click needs a selector or text".to_string());
            }
        }
        "type" => {
            if args.get("selector").and_then(Value::as_str).is_none_or(|s| s.is_empty()) {
                return Err("browser_type needs a selector".to_string());
            }
            if args.get("text").and_then(Value::as_str).is_none() {
                return Err("browser_type needs text".to_string());
            }
        }
        "eval" => {
            let script = args
                .get("script")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or("browser_eval needs a script")?;
            if script.len() > 20_000 {
                return Err("browser_eval script is too large".to_string());
            }
        }
        _ => {}
    }
    Ok(args)
}

/// Where a screenshot PNG may be written: under the engine HOME or shared
/// storage, never elsewhere. Relative paths resolve under HOME.
pub fn screenshot_path(home: &Path, requested: Option<&str>) -> Result<PathBuf, String> {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let path = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => {
            let pb = PathBuf::from(p);
            if pb.is_absolute() {
                pb
            } else {
                home.join(pb)
            }
        }
        None => home
            .join("browser-screenshots")
            .join(format!("browser-{stamp}.png")),
    };
    let shared = Path::new("/storage/emulated/0");
    // Reject traversal: normalize .. components lexically.
    let mut norm = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                norm.pop();
            }
            std::path::Component::CurDir => {}
            other => norm.push(other.as_os_str()),
        }
    }
    if norm.starts_with(home) || norm.starts_with(shared) {
        Ok(norm)
    } else {
        Err("screenshot path must be inside the workspace home or shared storage".to_string())
    }
}

pub fn truncate_text(value: &mut Value) {
    if let Some(text) = value.get("text").and_then(Value::as_str).map(str::to_string) {
        if text.chars().count() > MAX_TEXT_CHARS {
            let cut: String = text.chars().take(MAX_TEXT_CHARS).collect();
            value["text"] = json!(cut);
            value["truncated"] = json!(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_policy() {
        assert!(validate_browser_url("https://example.com/x").is_ok());
        assert!(validate_browser_url("http://localhost:3000/preview").is_ok());
        assert!(validate_browser_url("http://127.0.0.1:5173/").is_ok());
        assert!(validate_browser_url("http://127.0.0.1:45207/api/info").is_err());
        assert!(validate_browser_url("http://localhost:45207/").is_err());
        assert!(validate_browser_url("file:///etc/passwd").is_err());
        assert!(validate_browser_url("javascript:alert(1)").is_err());
        assert!(validate_browser_url("https://user:pass@example.com/").is_err());
        assert!(validate_browser_url("example.com").is_err());
    }

    #[test]
    fn screenshot_path_policy() {
        let home = Path::new("/data/home");
        assert!(screenshot_path(home, None).unwrap().starts_with(home));
        assert_eq!(
            screenshot_path(home, Some("shots/a.png")).unwrap(),
            PathBuf::from("/data/home/shots/a.png")
        );
        assert!(screenshot_path(home, Some("/etc/a.png")).is_err());
        assert!(screenshot_path(home, Some("../escape.png")).is_err());
        assert!(screenshot_path(home, Some("/storage/emulated/0/Pictures/a.png")).is_ok());
    }

    #[tokio::test]
    async fn hub_queue_resolve_stop() {
        let hub = BrowserHub::default();
        let (id, rx) = hub.enqueue("open", json!({"url": "https://example.com"}));
        let cmd = hub.next().unwrap();
        assert_eq!(cmd.id, id);
        hub.resolve(&id, Ok(json!({"url": "https://example.com/", "title": "Example"})));
        assert_eq!(rx.await.unwrap().unwrap()["title"], "Example");
        assert!(hub.status().open);
        let (_id2, rx2) = hub.enqueue("text", json!({}));
        hub.stop_all();
        assert!(rx2.await.unwrap().is_err());
        assert!(!hub.status().open);
        assert_eq!(hub.next().unwrap().action, "close");
        // Minimize keeps the page open; stop clears it.
        hub.set_open(true, "https://example.com/", "Example");
        hub.set_minimized(true);
        assert!(hub.status().open && hub.status().minimized);
        hub.set_minimized(false);
        assert!(hub.status().open && !hub.status().minimized);
        hub.set_minimized(true);
        hub.stop_all();
        assert!(!hub.status().open && !hub.status().minimized);
    }
}
