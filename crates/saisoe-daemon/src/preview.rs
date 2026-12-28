use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

const MAX_PROXY_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PreviewServer {
    pub port: u16,
    pub url: String,
    pub source: String,
    pub label: String,
}

fn url_port_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"https?://(?:127\.0\.0\.1|localhost|0\.0\.0\.0|\[::1?\]):(\d{4,5})").unwrap()
    })
}

fn infer_label(port: u16, context: &str) -> String {
    let low = context.to_ascii_lowercase();
    if low.contains("vite") {
        return "Vite".into();
    }
    if low.contains("next.js") || low.contains("nextjs") {
        return "Next.js".into();
    }
    if low.contains("astro") {
        return "Astro".into();
    }
    if low.contains("webpack") {
        return "Webpack".into();
    }
    if low.contains("python") || low.contains("flask") || low.contains("uvicorn") {
        return "Python Server".into();
    }
    match port {
        5173 | 5174 => "Vite".into(),
        3000 | 3001 => "Dev Server".into(),
        4173 => "Preview Build".into(),
        8000 | 8080 | 8888 => "HTTP Server".into(),
        _ => format!("Port {port}"),
    }
}

fn is_loopback_or_wildcard_v4(hex_ip: &str) -> bool {
    // /proc/net/tcp encodes IPv4 little-endian: 127.0.0.1 -> 0100007F, 0.0.0.0 -> 00000000
    hex_ip == "0100007F" || hex_ip == "00000000"
}

fn is_loopback_or_wildcard_v6(hex_ip: &str) -> bool {
    hex_ip == "00000000000000000000000000000000"
        || hex_ip == "00000000000000000000000001000000"
}

fn parse_proc_net_tcp(content: &str, is_v6: bool, daemon_port: u16, out: &mut BTreeMap<u16, PreviewServer>) {
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || cols[3] != "0A" {
            continue; // LISTEN state only
        }
        let Some((ip_hex, port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let ip_ok = if is_v6 {
            is_loopback_or_wildcard_v6(ip_hex)
        } else {
            is_loopback_or_wildcard_v4(ip_hex)
        };
        if !ip_ok {
            continue;
        }
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if port < 1024 || port == daemon_port {
            continue;
        }
        out.entry(port).or_insert_with(|| PreviewServer {
            port,
            url: format!("http://127.0.0.1:{port}"),
            source: "proc".into(),
            label: infer_label(port, ""),
        });
    }
}

pub fn discover_local_servers(daemon_port: u16, pty_snapshots: &[(String, String)]) -> Vec<PreviewServer> {
    let mut found: BTreeMap<u16, PreviewServer> = BTreeMap::new();

    if let Ok(tcp) = std::fs::read_to_string("/proc/net/tcp") {
        parse_proc_net_tcp(&tcp, false, daemon_port, &mut found);
    }
    if let Ok(tcp6) = std::fs::read_to_string("/proc/net/tcp6") {
        parse_proc_net_tcp(&tcp6, true, daemon_port, &mut found);
    }

    let re = url_port_regex();
    for (_pty_id, snap) in pty_snapshots {
        for cap in re.captures_iter(snap) {
            if let Some(m) = cap.get(1) {
                if let Ok(port) = m.as_str().parse::<u16>() {
                    if port >= 1024 && port != daemon_port {
                        let label = infer_label(port, snap);
                        found
                            .entry(port)
                            .and_modify(|s| {
                                if s.source == "proc" && label != format!("Port {port}") {
                                    s.label = label.clone();
                                    s.source = "proc+pty".into();
                                }
                            })
                            .or_insert_with(|| PreviewServer {
                                port,
                                url: format!("http://127.0.0.1:{port}"),
                                source: "pty".into(),
                                label,
                            });
                    }
                }
            }
        }
    }

    found.into_values().collect()
}

pub fn parse_daemon_port(daemon_url: &str) -> u16 {
    daemon_url
        .trim_end_matches('/')
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(45207)
}

const DESIGN_MODE_SCRIPT: &str = r#"<script data-saisoe-design="1">
(function(){
  if (window.__saisoeDesignLoaded) return;
  window.__saisoeDesignLoaded = true;
  var active = false;
  var overlay = null;
  var tip = null;

  function ensureOverlay(){
    if (overlay) return;
    overlay = document.createElement('div');
    overlay.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483646;border:2px solid #111112;background:rgba(17,17,18,0.08);box-shadow:0 0 0 1px rgba(255,255,255,0.85);display:none;transition:all 60ms ease;';
    tip = document.createElement('div');
    tip.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;background:#111112;color:#fff;font:11px/1.3 monospace;padding:2px 6px;border-radius:4px;display:none;max-width:260px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;';
    document.documentElement.appendChild(overlay);
    document.documentElement.appendChild(tip);
  }

  function selectorFor(el){
    if (!el || el.nodeType !== 1) return '';
    if (el.id) return '#' + el.id;
    var parts = [];
    var cur = el;
    for (var i = 0; i < 4 && cur && cur.nodeType === 1 && cur !== document.body; i++) {
      var seg = cur.tagName.toLowerCase();
      if (typeof cur.className === 'string' && cur.className.trim()) {
        var cls = cur.className.trim().split(/\s+/).slice(0, 2).join('.');
        if (cls) seg += '.' + cls;
      }
      parts.unshift(seg);
      cur = cur.parentElement;
    }
    return parts.join(' > ') || el.tagName.toLowerCase();
  }

  function highlight(el){
    if (!el || el === overlay || el === tip || el === document.documentElement) return;
    ensureOverlay();
    var r = el.getBoundingClientRect();
    overlay.style.display = 'block';
    overlay.style.left = r.left + 'px';
    overlay.style.top = r.top + 'px';
    overlay.style.width = r.width + 'px';
    overlay.style.height = r.height + 'px';
    tip.textContent = selectorFor(el) + ' (' + Math.round(r.width) + 'x' + Math.round(r.height) + ')';
    tip.style.display = 'block';
    tip.style.left = Math.max(4, Math.min(r.left, window.innerWidth - 220)) + 'px';
    tip.style.top = Math.max(4, r.top > 24 ? r.top - 22 : r.bottom + 4) + 'px';
  }

  function hide(){
    if (overlay) overlay.style.display = 'none';
    if (tip) tip.style.display = 'none';
  }

  function onMove(e){
    if (!active) return;
    highlight(e.target);
  }

  function onClick(e){
    if (!active) return;
    var el = e.target;
    if (!el || el === overlay || el === tip) return;
    e.preventDefault();
    e.stopPropagation();
    var r = el.getBoundingClientRect();
    var cs = window.getComputedStyle(el);
    var html = (el.outerHTML || '').slice(0, 800);
    var classes = typeof el.className === 'string' ? el.className.trim().split(/\s+/).filter(Boolean) : [];
    var payload = {
      type: 'saisoe:element-picked',
      element: {
        selector: selectorFor(el),
        tag: el.tagName.toLowerCase(),
        id: el.id || '',
        classes: classes,
        text: (el.innerText || el.textContent || '').trim().slice(0, 140),
        rect: { width: Math.round(r.width), height: Math.round(r.height) },
        styles: {
          display: cs.display,
          color: cs.color,
          backgroundColor: cs.backgroundColor,
          fontSize: cs.fontSize,
          fontWeight: cs.fontWeight,
          padding: cs.padding,
          margin: cs.margin,
          borderRadius: cs.borderRadius
        },
        html: html
      }
    };
    try { window.parent.postMessage(payload, window.location.origin); } catch (_) {}
  }

  window.addEventListener('mousemove', onMove, true);
  window.addEventListener('click', onClick, true);
  window.addEventListener('message', function(e){
    if (e.origin !== window.location.origin) return;
    if (e.data && e.data.type === 'saisoe:design-mode') {
      active = Boolean(e.data.enabled);
      if (!active) hide();
    }
  });
})();
</script>"#;

pub fn rewrite_preview_html(html: &str, port: u16) -> String {
    let prefix = format!("/api/preview/proxy/{port}/");
    let mut rewritten = html
        .replace("src=\"/", &format!("src=\"{prefix}"))
        .replace("src='/", &format!("src='{prefix}"))
        .replace("href=\"/", &format!("href=\"{prefix}"))
        .replace("href='/", &format!("href='{prefix}"))
        .replace("action=\"/", &format!("action=\"{prefix}"))
        .replace("action='/", &format!("action='{prefix}"));

    let base_tag = format!("<base href=\"{prefix}\">");
    if let Some(pos) = rewritten.to_ascii_lowercase().find("<head>") {
        let insert_at = pos + 6;
        rewritten.insert_str(insert_at, &base_tag);
    } else if !rewritten.to_ascii_lowercase().contains("<base ") {
        rewritten = format!("{base_tag}{rewritten}");
    }

    if let Some(pos) = rewritten.to_ascii_lowercase().rfind("</body>") {
        rewritten.insert_str(pos, DESIGN_MODE_SCRIPT);
    } else {
        rewritten.push_str(DESIGN_MODE_SCRIPT);
    }
    rewritten
}

fn is_hop_by_hop_or_blocked(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
            | "content-encoding"
            | "x-frame-options"
            | "content-security-policy"
            | "content-security-policy-report-only"
    )
}

pub async fn proxy_preview_request(
    port: u16,
    daemon_port: u16,
    rest_path: &str,
    query: Option<&str>,
    method: Method,
    req_headers: &HeaderMap,
    body_bytes: Bytes,
) -> Response {
    if port < 1024 || port == daemon_port {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("preview port {port} is not allowed") })),
        )
            .into_response();
    }
    if body_bytes.len() > MAX_PROXY_BODY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "request body exceeds 4 MiB preview proxy limit" })),
        )
            .into_response();
    }

    let clean_rest = rest_path.trim_start_matches('/');
    let target = match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("http://127.0.0.1:{port}/{clean_rest}?{q}"),
        None => format!("http://127.0.0.1:{port}/{clean_rest}"),
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let mut upstream = client.request(req_method, &target);
    for (k, v) in req_headers.iter() {
        let low = k.as_str().to_ascii_lowercase();
        if is_hop_by_hop_or_blocked(&low) || low == "cookie" || low == "authorization" || low == "accept-encoding" {
            continue;
        }
        upstream = upstream.header(k.as_str(), v.as_bytes());
    }
    if !body_bytes.is_empty() {
        upstream = upstream.body(body_bytes.to_vec());
    }

    let resp = match upstream.send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("preview target 127.0.0.1:{port} unreachable: {e}") })),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let mut out_headers = HeaderMap::new();
    for (k, v) in resp.headers().iter() {
        let low = k.as_str().to_ascii_lowercase();
        if is_hop_by_hop_or_blocked(&low) {
            continue;
        }
        if low == "location" {
            if let Ok(loc) = v.to_str() {
                if let Some(rel) = loc.strip_prefix('/') {
                    let rewritten_loc = format!("/api/preview/proxy/{port}/{rel}");
                    if let Ok(hv) = HeaderValue::from_str(&rewritten_loc) {
                        out_headers.insert(header::LOCATION, hv);
                        continue;
                    }
                }
            }
        }
        if let (Ok(hk), Ok(hv)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            out_headers.insert(hk, hv);
        }
    }

    let raw_bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("failed reading preview body: {e}") })),
            )
                .into_response();
        }
    };
    if raw_bytes.len() > MAX_PROXY_BODY_BYTES {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "preview response exceeded 4 MiB limit" })),
        )
            .into_response();
    }

    let final_body = if content_type.to_ascii_lowercase().contains("text/html") {
        let html = String::from_utf8_lossy(&raw_bytes);
        let rewritten = rewrite_preview_html(&html, port);
        out_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        Body::from(rewritten)
    } else {
        Body::from(raw_bytes)
    };

    let mut response = Response::new(final_body);
    *response.status_mut() = status;
    *response.headers_mut() = out_headers;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_pty_servers_and_excludes_daemon_port() {
        let snaps = vec![
            (
                "pty-1".into(),
                "VITE v5.4 ready\n  Local: http://localhost:5173/\n  Ignore: http://127.0.0.1:45207/\n".into(),
            ),
            (
                "pty-2".into(),
                "Serving on http://127.0.0.1:8080/api".into(),
            ),
        ];
        let list = discover_local_servers(45207, &snaps);
        assert!(list.iter().any(|s| s.port == 5173 && s.label == "Vite"));
        assert!(list.iter().any(|s| s.port == 8080));
        assert!(!list.iter().any(|s| s.port == 45207));
    }

    #[test]
    fn rewrites_html_with_base_assets_and_design_script() {
        let html = "<!doctype html><html><head><link rel=\"stylesheet\" href=\"/assets/app.css\"></head><body><script src=\"/main.js\"></script></body></html>";
        let out = rewrite_preview_html(html, 5173);
        assert!(out.contains("<base href=\"/api/preview/proxy/5173/\">"));
        assert!(out.contains("href=\"/api/preview/proxy/5173/assets/app.css\""));
        assert!(out.contains("src=\"/api/preview/proxy/5173/main.js\""));
        assert!(out.contains("saisoe:design-mode"));
        assert!(out.contains("saisoe:element-picked"));
    }

    #[tokio::test]
    async fn proxy_rejects_daemon_port_and_privileged_ports() {
        let headers = HeaderMap::new();
        let r1 = proxy_preview_request(45207, 45207, "", None, Method::GET, &headers, Bytes::new()).await;
        assert_eq!(r1.status(), StatusCode::BAD_REQUEST);
        let r2 = proxy_preview_request(80, 45207, "", None, Method::GET, &headers, Bytes::new()).await;
        assert_eq!(r2.status(), StatusCode::BAD_REQUEST);
    }
}
