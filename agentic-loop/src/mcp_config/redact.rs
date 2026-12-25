//! Redaction helpers for remote MCP endpoints.
//!
//! Remote MCP URLs may embed credentials (userinfo, `?api_key=…`, or
//! Zapier-style `/s/<secret>/mcp` paths). Anything shown in logs, error
//! strings or API responses must go through these helpers.

use super::model::MCPServerConfig;

/// Placeholder for masked material.
pub const MASK: &str = "•••";

/// Minimum length for a path segment to be considered a token.
const TOKEN_MIN_LEN: usize = 20;

/// Redact a URL for display: keep scheme, host, port and path segments; drop
/// userinfo, query and fragment; mask path segments that look like tokens.
pub fn redact_url(raw: &str) -> String {
    let raw = raw.trim();
    // Query and fragment are dropped entirely.
    let without_qf = raw
        .split_once(['?', '#'])
        .map_or(raw, |(head, _)| head);

    let (scheme, rest) = match without_qf.split_once("://") {
        Some((s, r)) => (Some(s), r),
        None => (None, without_qf),
    };

    let (authority, path) = if scheme.is_some() {
        let (a, p) = split_authority(rest);
        (Some(a), p)
    } else {
        (None, rest)
    };

    let mut out = String::with_capacity(raw.len());
    if let Some(s) = scheme {
        out.push_str(s);
        out.push_str("://");
    }
    if let Some(auth) = authority {
        // Drop userinfo (`user:pass@`).
        let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
        out.push_str(host);
    }
    let masked_path = path
        .split('/')
        .map(|seg| if looks_like_token(seg) { MASK } else { seg })
        .collect::<Vec<_>>()
        .join("/");
    out.push_str(&masked_path);
    out
}

/// Split `rest` (everything after `scheme://`, query/fragment already
/// removed) into authority and path. Tolerates an unencoded '/' inside a
/// userinfo password (`user:pa/ss@host/path`): when the part before the first
/// '/' looks like `user:<non-port>` and an '@' follows, the authority extends
/// to the host after that '@'.
fn split_authority(rest: &str) -> (&str, &str) {
    let Some(i) = rest.find('/') else {
        return (rest, "");
    };
    let head = &rest[..i];
    if !head.contains('@')
        && !head.starts_with('[')
        && let Some((_, after_colon)) = head.split_once(':')
    {
        let port_like =
            !after_colon.is_empty() && after_colon.chars().all(|c| c.is_ascii_digit());
        if !port_like && let Some(at_rel) = rest[i..].find('@') {
            let host_start = i + at_rel + 1;
            let end = rest[host_start..]
                .find('/')
                .map_or(rest.len(), |j| host_start + j);
            return (&rest[..end], &rest[end..]);
        }
    }
    (head, &rest[i..])
}

/// Heuristic: a long segment made of token characters with mixed character
/// classes (letters + digits, or upper + lower case).
fn looks_like_token(seg: &str) -> bool {
    if seg.chars().count() < TOKEN_MIN_LEN {
        return false;
    }
    if !seg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '=' | '+' | '%'))
    {
        return false;
    }
    let has_digit = seg.chars().any(|c| c.is_ascii_digit());
    let has_alpha = seg.chars().any(|c| c.is_ascii_alphabetic());
    let has_upper = seg.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = seg.chars().any(|c| c.is_ascii_lowercase());
    (has_digit && has_alpha) || (has_upper && has_lower)
}

/// Redact every `http://` / `https://` URL found in free text (e.g. an error
/// message produced by reqwest or the MCP SDK, which may echo a normalised
/// form of the configured URL).
pub fn redact_urls_in_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        // Case-insensitive scheme match; ASCII lowercasing keeps byte offsets.
        let lower = rest.to_ascii_lowercase();
        let next = ["https://", "http://"]
            .iter()
            .filter_map(|p| lower.find(p))
            .min();
        let Some(start) = next else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | ')' | ']' | '}' | ','))
            .unwrap_or(tail.len());
        out.push_str(&redact_url(&tail[..end]));
        rest = &tail[end..];
    }
    out
}

/// True for header names whose values are credentials: `Authorization`,
/// `Proxy-Authorization`, `Cookie`, or any name containing key / token /
/// secret / auth / session / password (case-insensitive).
pub fn is_sensitive_header(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    matches!(n.as_str(), "authorization" | "proxy-authorization" | "cookie")
        || ["key", "token", "secret", "auth", "session", "password"]
            .iter()
            .any(|w| n.contains(w))
}

/// Flag names (`--api-key`, `--token`, …) whose value is a credential.
fn is_sensitive_flag(flag: &str) -> bool {
    let f = flag.trim_start_matches('-').to_ascii_lowercase();
    ["key", "token", "secret", "password"].iter().any(|w| f.contains(w))
}

/// Mask values of secret-looking command-line arguments for display:
/// `--api-key=XYZ` → `--api-key=***`, and in `--token XYZ` the following
/// argument becomes `***`. Other arguments are returned unchanged.
pub fn mask_secret_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut mask_next = false;
    for arg in args {
        if mask_next && !arg.starts_with('-') {
            out.push("***".to_string());
            mask_next = false;
            continue;
        }
        mask_next = false;
        if arg.starts_with('-') {
            if let Some((flag, _)) = arg.split_once('=') {
                if is_sensitive_flag(flag) {
                    out.push(format!("{flag}=***"));
                    continue;
                }
            } else if is_sensitive_flag(arg) {
                mask_next = true;
            }
        }
        out.push(arg.clone());
    }
    out
}

/// Scrub secrets belonging to `cfg` from a message: the configured URL (raw
/// and with a trailing slash), any other URL in the text, values of
/// sensitive headers (see [`is_sensitive_header`]) and the OAuth client secret.
pub fn redact_secrets(message: &str, cfg: &MCPServerConfig) -> String {
    let mut msg = message.to_string();
    if let Some(url) = cfg.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        let redacted = redact_url(url);
        let with_slash = format!("{}/", url.trim_end_matches('/'));
        msg = msg.replace(&with_slash, &redacted).replace(url, &redacted);
    }
    let mut secrets: Vec<&str> = cfg
        .headers
        .iter()
        .filter(|(name, _)| is_sensitive_header(name))
        .map(|(_, v)| v.as_str())
        .collect();
    if let Some(s) = cfg.auth.as_ref().and_then(|a| a.client_secret.as_deref()) {
        secrets.push(s);
    }
    for s in secrets {
        let s = s.trim();
        // Also catch the bare token of "Bearer <token>".
        let bare = s.strip_prefix("Bearer ").unwrap_or(s).trim();
        for candidate in [s, bare] {
            if candidate.len() >= 4 {
                msg = msg.replace(candidate, MASK);
            }
        }
    }
    redact_urls_in_text(&msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_plain_urls() {
        assert_eq!(redact_url("https://mcp.deepwiki.com/mcp"), "https://mcp.deepwiki.com/mcp");
        assert_eq!(redact_url("http://127.0.0.1:1/mcp"), "http://127.0.0.1:1/mcp");
        assert_eq!(redact_url("https://mcp.stripe.com"), "https://mcp.stripe.com");
        // Long but low-entropy, human-readable segment is kept.
        assert_eq!(
            redact_url("https://x.example/a-very-long-descriptive-path/mcp"),
            "https://x.example/a-very-long-descriptive-path/mcp"
        );
    }

    #[test]
    fn drops_query_fragment_and_userinfo() {
        assert_eq!(
            redact_url("https://user:pw@mcp.example.com:8443/mcp?api_key=SECRET123#frag"),
            "https://mcp.example.com:8443/mcp"
        );
        assert_eq!(redact_url("https://h/mcp#tok=abc"), "https://h/mcp");
    }

    #[test]
    fn masks_token_path_segments() {
        assert_eq!(
            redact_url("https://actions.zapier.com/mcp/s/sk_aB3dE5fG7hJ9kL1mN3pQ5rS7/mcp"),
            "https://actions.zapier.com/mcp/s/•••/mcp"
        );
        assert_eq!(
            redact_url("https://h/s/0123456789abcdef0123456789abcdef/sse"),
            "https://h/s/•••/sse"
        );
    }

    #[test]
    fn redacts_urls_inside_text() {
        let t = "error sending request for url (https://h.example/mcp?key=ZZSECRET): refused";
        let r = redact_urls_in_text(t);
        assert!(!r.contains("ZZSECRET"), "{r}");
        assert!(r.contains("https://h.example/mcp"), "{r}");
        assert!(r.ends_with(": refused"), "{r}");
    }

    #[test]
    fn redact_secrets_scrubs_url_headers_and_client_secret() {
        let cfg = MCPServerConfig {
            url: Some("https://h.example/s/AbCdEfGh1234567890XyZw/mcp?token=QSECRET".into()),
            headers: [("Authorization".to_string(), "Bearer HDRSECRET99".to_string())].into(),
            auth: Some(super::super::model::McpAuthSettings {
                client_secret: Some("CLIENTSECRET".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let msg = "failed https://h.example/s/AbCdEfGh1234567890XyZw/mcp?token=QSECRET/ \
                   with HDRSECRET99 and CLIENTSECRET";
        let r = redact_secrets(msg, &cfg);
        for s in ["QSECRET", "AbCdEfGh1234567890XyZw", "HDRSECRET99", "CLIENTSECRET"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
        assert!(r.contains("https://h.example/s/•••/mcp"), "{r}");
    }

    // ---- Tester-added (PR1 re-verification) ----

    #[test]
    fn tester_plain_urls_unchanged() {
        for u in [
            "https://mcp.deepwiki.com/mcp",
            "https://mcp.context7.com/mcp",
            "http://localhost:8080/mcp",
            "https://api.example.com/v1/mcp/",
        ] {
            assert_eq!(redact_url(u), u);
        }
    }

    #[test]
    fn tester_userinfo_variants_dropped() {
        assert_eq!(redact_url("https://user:pass@host/mcp"), "https://host/mcp");
        assert_eq!(redact_url("https://tokenonly@host/mcp"), "https://host/mcp");
        // Unencoded '@' inside the password: last '@' separates host.
        assert_eq!(redact_url("https://u:p@ss@host/mcp"), "https://host/mcp");
        assert_eq!(redact_url("https://user:pass@host"), "https://host");
        assert_eq!(redact_url("https://user:pass@host?k=v"), "https://host");
    }

    #[test]
    fn tester_query_and_fragment_variants_dropped() {
        for (raw, want) in [
            ("https://h/mcp?api_key=S1", "https://h/mcp"),
            ("https://h/mcp?a=1&token=S2", "https://h/mcp"),
            ("https://h/mcp#access_token=S3", "https://h/mcp"),
            ("https://h/mcp#frag?x=S4", "https://h/mcp"),
            ("https://h?x=S5", "https://h"),
        ] {
            assert_eq!(redact_url(raw), want, "{raw}");
        }
    }

    #[test]
    fn tester_zapier_style_tokens_masked() {
        // Real-world shapes: long random alnum, hex, base64url with '-'/'_'.
        for tok in [
            "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6",
            "ZmFrZS10b2tlbi1mb3ItdGVzdGluZw",
            "sk-live_AbCdEfGhIjKlMnOpQrSt",
        ] {
            let raw = format!("https://actions.zapier.com/mcp/{tok}/sse");
            let r = redact_url(&raw);
            assert!(!r.contains(tok), "{tok} -> {r}");
        }
    }

    #[test]
    fn tester_redact_urls_in_text_various_terminators() {
        for t in [
            "url (http://u:PWX@h/s/AbCdEfGh1234567890XyZw/mcp?k=QX): refused",
            "error: https://h/mcp?k=QX\nnext line",
            "\"https://h/mcp#QX\"",
            "at https://u:PWX@h/mcp, retrying",
        ] {
            let r = redact_urls_in_text(t);
            for s in ["PWX", "QX", "AbCdEfGh1234567890XyZw"] {
                assert!(!r.contains(s), "leaked {s}: {r}");
            }
        }
    }

    #[test]
    fn password_with_unencoded_slash_is_dropped() {
        assert_eq!(
            redact_url("https://user:pa/ss@host.example/mcp"),
            "https://host.example/mcp"
        );
        assert_eq!(redact_url("https://user:pa/ss@host.example"), "https://host.example");
        // Port + '@' in the path is not mistaken for userinfo.
        assert_eq!(redact_url("https://h:8080/@scope/pkg"), "https://h:8080/@scope/pkg");
        assert_eq!(redact_url("https://h/@scope/pkg"), "https://h/@scope/pkg");
    }

    #[test]
    fn urls_in_text_match_case_insensitively() {
        let r = redact_urls_in_text("failed HTTPS://h.example/mcp?k=QSECRET and Http://x/y?z=Q2");
        assert!(!r.contains("QSECRET") && !r.contains("Q2"), "{r}");
        assert!(r.contains("HTTPS://h.example/mcp"), "{r}");
    }

    #[test]
    fn only_sensitive_header_values_are_scrubbed() {
        for n in ["Authorization", "proxy-authorization", "Cookie", "X-Api-Key",
                  "X-Auth-Token", "Session-Id", "x-password", "CLIENT_SECRET"] {
            assert!(is_sensitive_header(n), "{n}");
        }
        for n in ["Accept", "X-Luna-Test", "Content-Type", "MCP-Protocol-Version"] {
            assert!(!is_sensitive_header(n), "{n}");
        }
        let cfg = MCPServerConfig {
            headers: [
                ("X-Api-Key".to_string(), "APIKEYVALUE".to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ]
            .into(),
            ..Default::default()
        };
        let r = redact_secrets("got APIKEYVALUE with Accept application/json", &cfg);
        assert!(!r.contains("APIKEYVALUE"), "{r}");
        assert!(r.contains("application/json"), "non-sensitive value kept: {r}");
    }

    #[test]
    fn secret_args_are_masked() {
        let args: Vec<String> = [
            "-y", "pkg", "--api-key=AK1", "--token", "TK2", "--verbose",
            "--client-secret", "--next", "--password=PW3", "--keep=v", "plain",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        assert_eq!(
            mask_secret_args(&args),
            vec![
                "-y", "pkg", "--api-key=***", "--token", "***", "--verbose",
                "--client-secret", "--next", "--password=***", "--keep=v", "plain",
            ]
        );
    }

    // ---- Tester-added (PR1 B1 re-verification) ----

    #[test]
    fn tester_non_sensitive_header_values_survive_sensitive_ones_do_not() {
        let cfg = MCPServerConfig {
            url: Some("https://h.example/mcp".into()),
            headers: [
                ("Accept", "application/json"),
                ("User-Agent", "luna-test-agent/1.0"),
                ("X-Client-Version", "2024.12.1"),
                ("Authorization", "Bearer AUTHVAL_123"),
                ("Cookie", "sid=COOKIEVAL_456"),
                ("X-Goog-Api-Key", "GOOGKEY_789"),
                ("Mcp-Session-Id", "SESSVAL_000"),
                ("X-Access-Token", "ACCTOK_111"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let msg = "HTTP 401 from https://h.example/mcp: sent Accept=application/json \
                   UA=luna-test-agent/1.0 ver=2024.12.1 auth=Bearer AUTHVAL_123 bare=AUTHVAL_123 \
                   cookie=sid=COOKIEVAL_456 key=GOOGKEY_789 sess=SESSVAL_000 tok=ACCTOK_111";
        let r = redact_secrets(msg, &cfg);
        for keep in ["application/json", "luna-test-agent/1.0", "2024.12.1", "https://h.example/mcp"] {
            assert!(r.contains(keep), "non-sensitive {keep} dropped: {r}");
        }
        for s in ["AUTHVAL_123", "COOKIEVAL_456", "GOOGKEY_789", "SESSVAL_000", "ACCTOK_111"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
    }

    #[test]
    fn tester_secret_args_variants() {
        let v = |a: &[&str]| mask_secret_args(&a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        assert_eq!(v(&["--api-key=AK", "x"]), vec!["--api-key=***", "x"]);
        assert_eq!(v(&["--token", "TK"]), vec!["--token", "***"]);
        assert_eq!(v(&["--TOKEN", "TK"]), vec!["--TOKEN", "***"]);
        assert_eq!(v(&["--github_token=GT"]), vec!["--github_token=***"]);
        assert_eq!(v(&["--secret", "S", "--password", "P"]), vec!["--secret", "***", "--password", "***"]);
        // Trailing sensitive flag with no value: nothing to mask, no panic.
        assert_eq!(v(&["--token"]), vec!["--token"]);
        // Non-sensitive flags/values are unchanged.
        assert_eq!(v(&["-y", "@scope/pkg", "--port", "8080"]), vec!["-y", "@scope/pkg", "--port", "8080"]);
        assert!(v(&[]).is_empty());
    }
}
