//! Connectors settings tab: GitHub + Cloudflare tokens, entered once,
//! stored in the AndroidKeyStore vault (via the web host bridge, same
//! keys the daemon reads at startup), never written to engine config
//! files, `.gitconfig`, or logs, and never returned to the UI after
//! saving. Sessions/terminals receive them as environment variables:
//! `GH_TOKEN`/`GITHUB_TOKEN` and `CLOUDFLARE_API_TOKEN` /
//! `CLOUDFLARE_ACCOUNT_ID`, so git https, GitHub API calls and wrangler
//! work without re-typing or a browser login.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub const KEY_GITHUB_TOKEN: &str = "CONNECTOR_GITHUB_TOKEN";
pub const KEY_GITHUB_LABEL: &str = "CONNECTOR_GITHUB_LABEL";
pub const KEY_GITHUB_LAST_TEST: &str = "CONNECTOR_GITHUB_LAST_TEST";
pub const KEY_CLOUDFLARE_TOKEN: &str = "CONNECTOR_CLOUDFLARE_API_TOKEN";
pub const KEY_CLOUDFLARE_ACCOUNT_ID: &str = "CONNECTOR_CLOUDFLARE_ACCOUNT_ID";
pub const KEY_CLOUDFLARE_LABEL: &str = "CONNECTOR_CLOUDFLARE_LABEL";
pub const KEY_CLOUDFLARE_LAST_TEST: &str = "CONNECTOR_CLOUDFLARE_LAST_TEST";
pub const KEY_GITHUB_ACCESS: &str = "CONNECTOR_GITHUB_ACCESS";
pub const KEY_CLOUDFLARE_ACCESS: &str = "CONNECTOR_CLOUDFLARE_ACCESS";

/// Session kinds a connector can be toggled for, in UI order.
pub const ACCESS_IDS: &[&str] = &["claude", "codex", "agy", "opencode", "hermes", "terminal"];

/// Access map for one connector: default all on. The stored value is
/// the comma-separated list of DISABLED ids (empty/absent = all on).
pub fn access_map(secrets: &HashMap<String, String>, key: &str) -> serde_json::Map<String, Value> {
    let disabled: Vec<&str> = secrets
        .get(key)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    ACCESS_IDS
        .iter()
        .map(|id| (id.to_string(), Value::Bool(!disabled.contains(id))))
        .collect()
}

pub fn access_enabled(secrets: &HashMap<String, String>, key: &str, id: &str) -> bool {
    !secrets
        .get(key)
        .map(|v| v.split(',').any(|x| x.trim() == id))
        .unwrap_or(false)
}

/// Merge a partial `{id: bool}` toggle update into the stored
/// disabled-list value. Unknown ids are ignored.
pub fn merge_access(
    secrets: &HashMap<String, String>,
    key: &str,
    update: &serde_json::Map<String, Value>,
) -> String {
    let mut disabled: Vec<String> = secrets
        .get(key)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|x| ACCESS_IDS.contains(x))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    for id in ACCESS_IDS {
        if let Some(on) = update.get(*id).and_then(Value::as_bool) {
            disabled.retain(|d| d != id);
            if !on {
                disabled.push(id.to_string());
            }
        }
    }
    disabled.join(",")
}

const TEST_TIMEOUT: Duration = Duration::from_secs(20);

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `ok:<unix>` / `fail:<unix>:<short reason>` — no token material.
pub fn last_test_value(ok: bool, reason: &str) -> String {
    if ok {
        format!("ok:{}", now_unix())
    } else {
        format!("fail:{}:{}", now_unix(), reason.replace(['\n', ':'], " "))
    }
}

fn parse_last_test(raw: Option<&String>) -> Value {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else {
        return Value::Null;
    };
    let mut parts = raw.splitn(3, ':');
    let ok = parts.next() == Some("ok");
    let at: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let reason = parts.next().unwrap_or_default().trim().to_string();
    json!({ "ok": ok, "at": at, "reason": reason })
}

/// Status for the Connectors tab. Booleans + labels only; token values
/// and hints are never included.
pub fn connectors_status(secrets: &HashMap<String, String>) -> Value {
    let has = |k: &str| secrets.get(k).is_some_and(|v| !v.trim().is_empty());
    json!({
        "github": {
            "configured": has(KEY_GITHUB_TOKEN),
            "label": secrets.get(KEY_GITHUB_LABEL).cloned().unwrap_or_default(),
            "last_test": parse_last_test(secrets.get(KEY_GITHUB_LAST_TEST)),
            "access": access_map(secrets, KEY_GITHUB_ACCESS),
        },
        "cloudflare": {
            "configured": has(KEY_CLOUDFLARE_TOKEN),
            "account_configured": has(KEY_CLOUDFLARE_ACCOUNT_ID),
            "label": secrets.get(KEY_CLOUDFLARE_LABEL).cloned().unwrap_or_default(),
            "last_test": parse_last_test(secrets.get(KEY_CLOUDFLARE_LAST_TEST)),
            "access": access_map(secrets, KEY_CLOUDFLARE_ACCESS),
        },
    })
}

/// Environment pairs injected into a session of kind `access_id`
/// (one of [`ACCESS_IDS`]; `None` = no connector access). A connector
/// whose toggle is off for this kind contributes nothing at all.
pub fn connector_env(
    secrets: &HashMap<String, String>,
    access_id: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = Vec::new();
    let Some(id) = access_id.filter(|id| ACCESS_IDS.contains(id)) else {
        return env;
    };
    if access_enabled(secrets, KEY_GITHUB_ACCESS, id) {
        if let Some(t) = secrets
            .get(KEY_GITHUB_TOKEN)
            .filter(|v| !v.trim().is_empty())
        {
            env.push(("GH_TOKEN".into(), t.clone()));
            env.push(("GITHUB_TOKEN".into(), t.clone()));
        }
    }
    if access_enabled(secrets, KEY_CLOUDFLARE_ACCESS, id) {
        if let Some(t) = secrets
            .get(KEY_CLOUDFLARE_TOKEN)
            .filter(|v| !v.trim().is_empty())
        {
            env.push(("CLOUDFLARE_API_TOKEN".into(), t.clone()));
        }
        if let Some(a) = secrets
            .get(KEY_CLOUDFLARE_ACCOUNT_ID)
            .filter(|v| !v.trim().is_empty())
        {
            env.push(("CLOUDFLARE_ACCOUNT_ID".into(), a.clone()));
        }
    }
    env
}

/// Writes `$PREFIX/bin/saisoe-git-credential` (reads the token from the
/// session environment at call time) and points the global git config
/// for github.com at it. The token itself is never written anywhere;
/// `.gitconfig` only gains the helper path. Idempotent.
pub fn ensure_git_credential_helper(prefix: &Path, home: &Path) {
    let helper = prefix.join("bin/saisoe-git-credential");
    let script = "#!/system/bin/sh\n\
        # [SaIsoE Code] git credential helper: token from session env only.\n\
        if [ \"$1\" = \"get\" ]; then\n\
        \x20 token=\"${GH_TOKEN:-${GITHUB_TOKEN:-}}\"\n\
        \x20 if [ -n \"$token\" ]; then\n\
        \x20   echo \"username=x-access-token\"\n\
        \x20   echo \"password=$token\"\n\
        \x20 fi\n\
        fi\n";
    if let Some(parent) = helper.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::read_to_string(&helper).ok().as_deref() != Some(script) {
        let _ = std::fs::write(&helper, script);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755));
    }

    let _ = std::fs::create_dir_all(home);
    let gitconfig = home.join(".gitconfig");
    let existing = std::fs::read_to_string(&gitconfig).unwrap_or_default();
    let helper_str = helper.to_string_lossy().to_string();
    if existing.contains("saisoe-git-credential") {
        return;
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&format!(
        "[credential \"https://github.com\"]\n\thelper = {helper_str}\n"
    ));
    let _ = std::fs::write(&gitconfig, content);
}

pub struct TestOutcome {
    pub ok: bool,
    pub label: String,
    pub message: String,
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(TEST_TIMEOUT)
        .user_agent("SaIsoE-Code")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// `GET api.github.com/user` with the PAT; label = login on success.
/// Error text carries the HTTP status only, never the token or body.
pub async fn test_github(token: &str) -> TestOutcome {
    let resp = http_client()
        .get("https://api.github.com/user")
        .header("Accept", "application/vnd.github+json")
        .bearer_auth(token)
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let login = r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("login").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            TestOutcome {
                ok: true,
                label: login.clone(),
                message: if login.is_empty() {
                    "GitHub token accepted.".into()
                } else {
                    format!("Connected to GitHub as {login}.")
                },
            }
        }
        Ok(r) => TestOutcome {
            ok: false,
            label: String::new(),
            message: format!(
                "GitHub rejected the token (HTTP {}). Check the PAT and its scopes.",
                r.status().as_u16()
            ),
        },
        Err(_) => TestOutcome {
            ok: false,
            label: String::new(),
            message: "Could not reach api.github.com. Check the connection and test again.".into(),
        },
    }
}

/// Cloudflare token verify endpoint; when an account id is given, also
/// reads the account name as the label. Status-only errors.
pub async fn test_cloudflare(token: &str, account_id: &str) -> TestOutcome {
    let client = http_client();
    let resp = client
        .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
        .bearer_auth(token)
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let body: Value = r.json().await.unwrap_or(Value::Null);
            let active = body
                .get("result")
                .and_then(|v| v.get("status"))
                .and_then(Value::as_str)
                == Some("active");
            if !active {
                return TestOutcome {
                    ok: false,
                    label: String::new(),
                    message: "Cloudflare token is not active.".into(),
                };
            }
            let mut label = String::new();
            if !account_id.trim().is_empty() {
                if let Ok(ar) = client
                    .get(format!(
                        "https://api.cloudflare.com/client/v4/accounts/{}",
                        account_id.trim()
                    ))
                    .bearer_auth(token)
                    .send()
                    .await
                {
                    if ar.status().is_success() {
                        if let Ok(v) = ar.json::<Value>().await {
                            label = v
                                .get("result")
                                .and_then(|x| x.get("name"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                        }
                    }
                }
            }
            TestOutcome {
                ok: true,
                label: label.clone(),
                message: if label.is_empty() {
                    "Cloudflare token verified.".into()
                } else {
                    format!("Cloudflare token verified for {label}.")
                },
            }
        }
        Ok(r) => TestOutcome {
            ok: false,
            label: String::new(),
            message: format!(
                "Cloudflare rejected the token (HTTP {}). Check the API token.",
                r.status().as_u16()
            ),
        },
        Err(_) => TestOutcome {
            ok: false,
            label: String::new(),
            message: "Could not reach api.cloudflare.com. Check the connection and test again."
                .into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_env_never_leak_token_in_status() {
        let mut secrets = HashMap::new();
        secrets.insert(KEY_GITHUB_TOKEN.into(), "ghp_fake_secret_value".into());
        secrets.insert(KEY_CLOUDFLARE_TOKEN.into(), "cf_fake_secret_value".into());
        secrets.insert(KEY_CLOUDFLARE_ACCOUNT_ID.into(), "acct123".into());
        secrets.insert(KEY_GITHUB_LABEL.into(), "kyra".into());
        secrets.insert(KEY_GITHUB_LAST_TEST.into(), last_test_value(true, ""));
        let status = connectors_status(&secrets).to_string();
        assert!(!status.contains("ghp_fake"), "{status}");
        assert!(!status.contains("cf_fake"), "{status}");
        assert!(status.contains("\"configured\":true"));
        assert!(status.contains("kyra"));
        let env = connector_env(&secrets, Some("claude"));
        assert!(env.contains(&("GH_TOKEN".into(), "ghp_fake_secret_value".into())));
        assert!(env.contains(&("GITHUB_TOKEN".into(), "ghp_fake_secret_value".into())));
        assert!(env.contains(&("CLOUDFLARE_API_TOKEN".into(), "cf_fake_secret_value".into())));
        assert!(env.contains(&("CLOUDFLARE_ACCOUNT_ID".into(), "acct123".into())));
        assert!(connector_env(&HashMap::new(), Some("claude")).is_empty());
        assert!(connector_env(&secrets, None).is_empty());
    }

    #[test]
    fn per_engine_access_toggles_default_on_and_gate_env() {
        let mut secrets = HashMap::new();
        secrets.insert(KEY_GITHUB_TOKEN.into(), "ghp_fake".into());
        secrets.insert(KEY_CLOUDFLARE_TOKEN.into(), "cf_fake".into());
        for id in ACCESS_IDS {
            let env = connector_env(&secrets, Some(id));
            assert!(env.iter().any(|(k, _)| k == "GH_TOKEN"), "{id}");
            assert!(env.iter().any(|(k, _)| k == "CLOUDFLARE_API_TOKEN"), "{id}");
        }
        let update: serde_json::Map<String, Value> =
            serde_json::from_value(json!({ "agy": false })).unwrap();
        let stored = merge_access(&secrets, KEY_GITHUB_ACCESS, &update);
        secrets.insert(KEY_GITHUB_ACCESS.into(), stored);
        let agy_env = connector_env(&secrets, Some("agy"));
        assert!(!agy_env
            .iter()
            .any(|(k, _)| k == "GH_TOKEN" || k == "GITHUB_TOKEN"));
        assert!(agy_env.iter().any(|(k, _)| k == "CLOUDFLARE_API_TOKEN"));
        assert!(connector_env(&secrets, Some("claude"))
            .iter()
            .any(|(k, _)| k == "GH_TOKEN"));
        let status = connectors_status(&secrets);
        assert_eq!(status["github"]["access"]["agy"], json!(false));
        assert_eq!(status["github"]["access"]["claude"], json!(true));
        assert_eq!(status["cloudflare"]["access"]["agy"], json!(true));
        let update: serde_json::Map<String, Value> =
            serde_json::from_value(json!({ "agy": true })).unwrap();
        assert_eq!(merge_access(&secrets, KEY_GITHUB_ACCESS, &update), "");
    }

    #[test]
    fn git_helper_reads_env_and_gitconfig_has_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("usr");
        let home = prefix.join("home");
        ensure_git_credential_helper(&prefix, &home);
        ensure_git_credential_helper(&prefix, &home); // idempotent
        let helper = std::fs::read_to_string(prefix.join("bin/saisoe-git-credential")).unwrap();
        assert!(helper.contains("GH_TOKEN"));
        assert!(!helper.contains("ghp_"));
        let gitconfig = std::fs::read_to_string(home.join(".gitconfig")).unwrap();
        assert_eq!(gitconfig.matches("saisoe-git-credential").count(), 1);
        assert!(gitconfig.contains("[credential \"https://github.com\"]"));
        // Helper answers from env, silent without a token.
        let out = std::process::Command::new("/bin/sh")
            .arg(prefix.join("bin/saisoe-git-credential"))
            .arg("get")
            .env("GH_TOKEN", "ghp_fake_secret_value")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("username=x-access-token"), "{text}");
        assert!(text.contains("password=ghp_fake_secret_value"), "{text}");
        let out = std::process::Command::new("/bin/sh")
            .arg(prefix.join("bin/saisoe-git-credential"))
            .arg("get")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .output()
            .unwrap();
        assert!(out.stdout.is_empty());
    }
}
