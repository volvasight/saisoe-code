//! Model scanning for the Models settings tab: list what a provider key can
//! actually use (`GET /v1/models`) so the model/combo field can be picked
//! instead of typed from memory. Keys are used for the upstream call only —
//! never logged and never returned to the UI.

use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use std::time::Duration;

pub const NVIDIA_MODELS_URL: &str = "https://integrate.api.nvidia.com/v1/models";
const SCAN_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScannedModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
}

/// Parses an OpenAI-style `/v1/models` body: `{ "data": [{ "id": ... }] }`.
/// Entries without a usable id are skipped; duplicates collapse, order kept.
pub fn parse_models_response(body: &Value) -> Result<Vec<ScannedModel>, String> {
    let data = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "provider response has no model list (data[])".to_string())?;
    let mut models: Vec<ScannedModel> = Vec::new();
    for entry in data {
        let Some(id) = entry.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() || models.iter().any(|m| m.id == id) {
            continue;
        }
        let owned_by = entry
            .get("owned_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        models.push(ScannedModel {
            id: id.to_string(),
            owned_by,
        });
    }
    Ok(models)
}

/// Error text shown in the UI for a failed scan. Carries the upstream HTTP
/// status only — never the raw body (it may echo request details).
pub fn scan_error_message(provider: &str, status: Option<u16>) -> String {
    match status {
        Some(401) | Some(403) => {
            format!("{provider} rejected the key (HTTP {}). Check the key and scan again.", status.unwrap())
        }
        Some(429) => format!("{provider} rate-limited the scan (HTTP 429). Try again in a minute."),
        Some(code) => format!("{provider} model scan failed (HTTP {code})."),
        None => format!("Could not reach {provider} to scan models. Check the address and connection."),
    }
}

fn retryable_with_next_key(status: Option<u16>) -> bool {
    matches!(status, Some(401) | Some(403) | Some(429))
}

struct ScanFailure {
    status: Option<u16>,
    message: String,
}

async fn fetch_models(url: &str, key: &str, provider: &str) -> Result<Vec<ScannedModel>, ScanFailure> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut req = client.get(url).header("Accept", "application/json");
    if !key.is_empty() {
        req = req.bearer_auth(key);
    }
    let resp = tokio::time::timeout(SCAN_TIMEOUT, req.send())
        .await
        .map_err(|_| ScanFailure {
            status: None,
            message: format!("{provider} model scan timed out. Check the address and connection."),
        })?
        .map_err(|_| ScanFailure {
            status: None,
            message: scan_error_message(provider, None),
        })?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Err(ScanFailure {
            status: Some(status),
            message: scan_error_message(provider, Some(status)),
        });
    }
    let body: Value = tokio::time::timeout(SCAN_TIMEOUT, resp.json())
        .await
        .map_err(|_| ScanFailure {
            status: None,
            message: format!("{provider} model scan timed out reading the response."),
        })?
        .map_err(|_| ScanFailure {
            status: Some(status),
            message: format!("{provider} returned a model list that could not be read."),
        })?;
    parse_models_response(&body).map_err(|e| ScanFailure {
        status: Some(status),
        message: format!("{provider}: {e}."),
    })
}

/// Tries keys in order; an auth/rate-limit failure moves to the next key.
/// Any other failure (network, 5xx, bad body) stops immediately.
async fn scan_with_keys<F, Fut>(keys: &[String], mut attempt: F) -> Result<Vec<ScannedModel>, String>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Vec<ScannedModel>, ScanFailure>>,
{
    if keys.is_empty() {
        return Err("No key to scan with — paste a key first.".to_string());
    }
    let mut last_message = String::new();
    for (i, key) in keys.iter().enumerate() {
        match attempt(key.clone()).await {
            Ok(models) => return Ok(models),
            Err(failure) => {
                last_message = failure.message;
                if retryable_with_next_key(failure.status) && i + 1 < keys.len() {
                    continue;
                }
                return Err(last_message);
            }
        }
    }
    Err(last_message)
}

/// 9router scan: one key (form value wins over the saved one, handled by the
/// caller), address already canonicalised to a root without `/v1`.
pub async fn scan_nine_router(root: &str, key: &str) -> Result<Vec<ScannedModel>, String> {
    let url = format!("{root}/v1/models");
    scan_with_keys(&[key.to_string()], |k| {
        let url = url.clone();
        async move { fetch_models(&url, &k, "9router").await }
    })
    .await
}

/// NVIDIA scan: rotate through the keys until one answers.
pub async fn scan_nvidia(keys: &[String]) -> Result<Vec<ScannedModel>, String> {
    scan_with_keys(keys, |k| async move {
        fetch_models(NVIDIA_MODELS_URL, &k, "NVIDIA").await
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn parses_openai_models_list() {
        let body = json!({
            "object": "list",
            "data": [
                {"id": "Buddy", "owned_by": "combo"},
                {"id": "nvidia/llama-3.3-nemotron-super-49b-v1.5", "owned_by": "nvidia"},
                {"id": "Buddy"},
                {"id": "  "},
                {"owned_by": "nobody"},
                {"id": "qwen/qwen3-coder-480b-a35b-instruct"}
            ]
        });
        let models = parse_models_response(&body).unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "Buddy");
        assert_eq!(models[0].owned_by.as_deref(), Some("combo"));
        assert_eq!(models[2].owned_by, None);
    }

    #[test]
    fn rejects_body_without_data() {
        assert!(parse_models_response(&json!({"error": "nope"})).is_err());
        assert!(parse_models_response(&json!({"data": {}})).is_err());
        assert_eq!(parse_models_response(&json!({"data": []})).unwrap().len(), 0);
    }

    #[test]
    fn error_messages_carry_status_not_body() {
        assert!(scan_error_message("NVIDIA", Some(401)).contains("401"));
        assert!(scan_error_message("9router", Some(429)).contains("429"));
        assert!(scan_error_message("9router", Some(500)).contains("500"));
        assert!(scan_error_message("9router", None).contains("Could not reach"));
    }

    #[tokio::test]
    async fn nvidia_scan_rotates_past_bad_keys() {
        let calls = Arc::new(AtomicUsize::new(0));
        let keys = vec!["bad".to_string(), "limited".to_string(), "good".to_string()];
        let models = scan_with_keys(&keys, |key| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                match key.as_str() {
                    "bad" => Err(ScanFailure {
                        status: Some(401),
                        message: scan_error_message("NVIDIA", Some(401)),
                    }),
                    "limited" => Err(ScanFailure {
                        status: Some(429),
                        message: scan_error_message("NVIDIA", Some(429)),
                    }),
                    _ => Ok(vec![ScannedModel {
                        id: "m1".into(),
                        owned_by: None,
                    }]),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn scan_stops_on_non_retryable_failure() {
        let calls = Arc::new(AtomicUsize::new(0));
        let keys = vec!["a".to_string(), "b".to_string()];
        let err = scan_with_keys(&keys, |_key| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(ScanFailure {
                    status: Some(500),
                    message: scan_error_message("NVIDIA", Some(500)),
                })
            }
        })
        .await
        .unwrap_err();
        assert!(err.contains("500"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn scan_without_keys_errors_clearly() {
        let err = scan_with_keys(&[], |_key| async {
            Ok::<Vec<ScannedModel>, ScanFailure>(Vec::new())
        })
        .await
        .unwrap_err();
        assert!(err.contains("paste a key"));
    }
}
