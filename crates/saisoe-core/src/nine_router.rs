//! Canonicalisation of a user-entered 9router base URL.
//!
//! The preset stores one canonical root: `scheme://host[:port][/prefix]`.
//! Every engine derives its own endpoint from that root (Claude Code uses the
//! root as-is, OpenAI-compatible engines append `/v1`, and so on), so the
//! address the user pastes may carry any of the usual endpoint suffixes.

/// Endpoint suffixes that are stripped (repeatedly) from the pasted address.
const KNOWN_SUFFIXES: &[&str] = &[
    "/v1/messages",
    "/v1/chat/completions",
    "/v1/responses",
    "/chat/completions",
    "/v1beta",
    "/v1",
];

/// Turns a pasted 9router address into its canonical root.
///
/// - Strips userinfo, query string and fragment.
/// - Strips trailing slashes and repeated known endpoint suffixes
///   (`/v1`, `/v1beta`, `/v1/messages`, `/v1/chat/completions`,
///   `/v1/responses`, `/chat/completions`).
/// - Keeps a reverse-proxy path prefix (`https://host/router/v1` keeps
///   `/router`).
/// - Rejects unknown endpoint-like suffixes such as `/v1/models`.
/// - A scheme-less address is accepted for local hosts (localhost, IPs,
///   `*.ts.net`, `*.local`, single-label LAN names) and read as `http://`;
///   public hosts must carry an explicit scheme so a key is never sent over
///   plain HTTP by accident.
pub fn canonicalize_nine_router_root(raw: &str) -> Result<String, String> {
    let mut input = raw.trim().to_string();
    if input.is_empty() {
        return Err("9router address is empty".into());
    }
    if input
        .chars()
        .any(|c| c.is_control() || c == ' ' || c == '\\')
    {
        return Err("9router address contains spaces or invalid characters".into());
    }
    // Fragment and query never belong to a base URL.
    if let Some(i) = input.find('#') {
        input.truncate(i);
    }
    if let Some(i) = input.find('?') {
        input.truncate(i);
    }

    let (scheme, rest) = match input.split_once("://") {
        Some((s, r)) => {
            let s = s.to_ascii_lowercase();
            if s != "http" && s != "https" {
                return Err(format!(
                    "9router address scheme must be http or https, not {s}"
                ));
            }
            (s, r.to_string())
        }
        None => {
            let host_part = input.split('/').next().unwrap_or_default();
            let host_only = host_part.rsplit('@').next().unwrap_or_default();
            let host_only = host_only
                .strip_prefix('[')
                .and_then(|h| h.split(']').next())
                .unwrap_or_else(|| host_only.split(':').next().unwrap_or_default());
            if is_local_host(host_only) {
                ("http".to_string(), input.clone())
            } else {
                return Err(
                    "9router address needs an explicit scheme (https://…) for a public host".into(),
                );
            }
        }
    };

    let (authority, path) = match rest.find('/') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.clone(), String::new()),
    };
    // Strip userinfo: credentials belong in the key field, never in the URL.
    let authority = authority.rsplit('@').next().unwrap_or_default().to_string();
    if authority.is_empty() {
        return Err("9router address has no host".into());
    }

    let (host, port) = parse_authority(&authority)?;
    let prefix = canonicalize_path(&path)?;

    let default_port = if scheme == "https" { 443 } else { 80 };
    let mut root = format!("{scheme}://{host}");
    if let Some(p) = port.filter(|p| *p != default_port) {
        root.push_str(&format!(":{p}"));
    }
    root.push_str(&prefix);
    Ok(root)
}

fn is_local_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" || h == "::1" {
        return true;
    }
    if h.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if !h.contains('.') {
        return true; // single-label LAN / Tailscale MagicDNS name
    }
    [".ts.net", ".local", ".lan", ".home", ".internal"]
        .iter()
        .any(|suffix| h.ends_with(suffix))
}

fn parse_authority(authority: &str) -> Result<(String, Option<u16>), String> {
    let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 literal: [::1] or [::1]:20128
        let (addr, tail) = rest
            .split_once(']')
            .ok_or_else(|| "9router address has an unterminated IPv6 host".to_string())?;
        if addr.is_empty()
            || !addr
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '%'))
        {
            return Err("9router address has an invalid IPv6 host".into());
        }
        let port = match tail.strip_prefix(':') {
            Some(p) => Some(p),
            None if tail.is_empty() => None,
            None => return Err("9router address is malformed after the IPv6 host".into()),
        };
        (format!("[{}]", addr.to_ascii_lowercase()), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                (h.to_string(), Some(p))
            }
            Some((_, p)) if p.is_empty() => {
                return Err("9router address has an empty port".into());
            }
            _ => (authority.to_string(), None),
        }
    };

    let port = match port_str {
        Some(p) => {
            let value: u32 = p
                .parse()
                .map_err(|_| "9router address port is not a number".to_string())?;
            if value == 0 || value > 65535 {
                return Err("9router address port is out of range".into());
            }
            Some(value as u16)
        }
        None => None,
    };

    if host.starts_with('[') {
        return Ok((host, port));
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host.starts_with(['.', '-'])
        || host.ends_with('-')
        || host.contains("..")
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
    {
        return Err("9router address has an invalid host".into());
    }
    // An all-numeric dotted host must be a real IPv4 address.
    if host.chars().all(|c| c.is_ascii_digit() || c == '.')
        && host.parse::<std::net::Ipv4Addr>().is_err()
    {
        return Err("9router address has an invalid IPv4 host".into());
    }
    Ok((host, port))
}

fn canonicalize_path(path: &str) -> Result<String, String> {
    // Normalise dot segments and duplicate slashes in the prefix.
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err("9router address path escapes its root".into());
                }
            }
            s => segments.push(s),
        }
    }
    let mut prefix = if segments.is_empty() {
        String::new()
    } else {
        format!("/{}", segments.join("/"))
    };

    // Strip known endpoint suffixes, repeatedly (e.g. /v1/v1, /v1/chat/completions/v1).
    loop {
        let mut stripped = false;
        for suffix in KNOWN_SUFFIXES {
            if let Some(head) = prefix.strip_suffix(suffix) {
                prefix = head.to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }

    // Anything endpoint-like that remains is not a base URL we can derive
    // engine endpoints from (e.g. /v1/models, /v1beta/models/x:generateContent).
    let remaining: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
    if remaining
        .iter()
        .any(|s| s.eq_ignore_ascii_case("v1") || s.eq_ignore_ascii_case("v1beta"))
    {
        return Err(
            "9router address ends in an unknown endpoint suffix; paste the base address (host and port, optionally /v1)"
                .into(),
        );
    }
    if let Some(last) = remaining.last() {
        if ["messages", "responses", "completions"]
            .iter()
            .any(|w| last.eq_ignore_ascii_case(w))
        {
            return Err(
                "9router address ends in an unknown endpoint suffix; paste the base address (host and port, optionally /v1)"
                    .into(),
            );
        }
    }
    Ok(prefix)
}

#[cfg(test)]
mod tests {
    use super::canonicalize_nine_router_root as canon;

    #[test]
    fn plain_roots_pass_through() {
        assert_eq!(
            canon("http://127.0.0.1:20128").unwrap(),
            "http://127.0.0.1:20128"
        );
        assert_eq!(
            canon("http://localhost:20128/").unwrap(),
            "http://localhost:20128"
        );
        assert_eq!(
            canon("https://router.example.com").unwrap(),
            "https://router.example.com"
        );
        assert_eq!(canon("http://[::1]:20128").unwrap(), "http://[::1]:20128");
    }

    #[test]
    fn scheme_less_local_addresses_default_to_http() {
        assert_eq!(canon("127.0.0.1:20128").unwrap(), "http://127.0.0.1:20128");
        assert_eq!(
            canon("localhost:20128/v1").unwrap(),
            "http://localhost:20128"
        );
        assert_eq!(
            canon("my-laptop.tail1234.ts.net:20128").unwrap(),
            "http://my-laptop.tail1234.ts.net:20128"
        );
        assert_eq!(
            canon("100.101.102.103:20128").unwrap(),
            "http://100.101.102.103:20128"
        );
        assert!(
            canon("router.example.com:20128").is_err(),
            "public host needs a scheme"
        );
    }

    #[test]
    fn known_suffixes_are_stripped_repeatedly() {
        for suffix in [
            "/v1",
            "/v1/",
            "/v1beta",
            "/v1/messages",
            "/v1/chat/completions",
            "/v1/responses",
            "/chat/completions",
            "/v1/v1",
            "/v1/chat/completions/v1",
            "/v1beta/v1/messages",
        ] {
            assert_eq!(
                canon(&format!("http://127.0.0.1:20128{suffix}")).unwrap(),
                "http://127.0.0.1:20128",
                "suffix {suffix}"
            );
        }
    }

    #[test]
    fn reverse_proxy_prefix_is_kept() {
        assert_eq!(
            canon("https://example.com/router/v1").unwrap(),
            "https://example.com/router"
        );
        assert_eq!(
            canon("https://example.com/a/b/v1/messages").unwrap(),
            "https://example.com/a/b"
        );
        assert_eq!(
            canon("https://example.com/router/").unwrap(),
            "https://example.com/router"
        );
    }

    #[test]
    fn userinfo_query_and_fragment_are_stripped() {
        assert_eq!(
            canon("http://user:pass@127.0.0.1:20128/v1?key=abc#frag").unwrap(),
            "http://127.0.0.1:20128"
        );
    }

    #[test]
    fn unknown_endpoint_suffixes_are_rejected() {
        for bad in [
            "http://127.0.0.1:20128/v1/models",
            "http://127.0.0.1:20128/v1beta/models/gemini:generateContent",
            "http://127.0.0.1:20128/router/v1/models",
            "http://127.0.0.1:20128/v1/embeddings",
            "http://127.0.0.1:20128/messages",
        ] {
            assert!(canon(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn malformed_addresses_are_rejected() {
        for bad in [
            "",
            "   ",
            "ftp://127.0.0.1:20128",
            "http://",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:",
            "http://999.1.1.1:20128",
            "http://exa mple.com",
            "http://[::1",
        ] {
            assert!(canon(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn default_ports_and_case_are_normalised() {
        assert_eq!(canon("HTTP://LOCALHOST:80/v1").unwrap(), "http://localhost");
        assert_eq!(
            canon("https://Example.COM:443/").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            canon("https://example.com:8443/v1").unwrap(),
            "https://example.com:8443"
        );
    }
}
