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

/// Whether a name (env var key, CLI flag) denotes a credential: contains
/// key / token / secret / auth / passw(ord) / passphrase / private / session /
/// credential / cookie / bearer, or has a `pat` / `pwd` / `pass` / `dsn`
/// segment (`GITHUB_PAT`, `DB_PASS`, `SENTRY_DSN`, `--pat`, but not `PATH`).
/// Case-insensitive; segments split on `-`, `_` and `.`.
fn is_sensitive_name(name: &str) -> bool {
    is_strong_sensitive_name(name) || {
        let n = name.trim().trim_start_matches('-').to_ascii_lowercase();
        ["key", "auth", "private", "session"].iter().any(|w| n.contains(w))
    }
}

/// Names that unambiguously denote a credential (contain passw(ord) /
/// passphrase / secret / token / credential / cookie / bearer / api_key /
/// access_key (any `-` / `_` / `.` separator or none, e.g. `OPENAI_API_KEY`,
/// `--api-key`, `AWS_ACCESS_KEY_ID`), or have a `pat` / `pwd` / `pass` /
/// `dsn` segment): their values are always masked, whatever they look like
/// (`DB_PASSWORD=84731925`). The remaining sensitive words (key / auth /
/// private / session) are "weak": they also name settings (`KEY_FILE`,
/// `AUTH_ENABLED`, `SESSION_TIMEOUT`).
fn is_strong_sensitive_name(name: &str) -> bool {
    let n = name.trim().trim_start_matches('-').to_ascii_lowercase();
    let joined = n.replace(['-', '_', '.'], "");
    ["token", "secret", "passw", "passphrase", "credential", "cookie", "bearer"]
        .iter()
        .any(|w| n.contains(w))
        || ["apikey", "accesskey"].iter().any(|w| joined.contains(w))
        || n.split(['-', '_', '.']).any(|seg| matches!(seg, "pat" | "pwd" | "pass" | "dsn"))
}

/// Whether a value embeds credential pairs (`AccountKey=…`,
/// `SharedAccessKey=…`, `password=…`, `Pwd=…`, `secret=…`, `token=…`,
/// `sig=…`, …; case-insensitive), as in connection strings and SAS / query
/// strings. `key=` / `password=` / `secret=` / `accountkey=` match anywhere
/// (also inside longer names such as `SharedAccessKey=`, `ApiKey=`); the
/// short names `pass=` / `pwd=` / `sig=` / `token=` / `access_token=` must
/// start the value or follow a non-alphanumeric character (`;`, `&`, `?`,
/// space, …), so `bypass=1` doesn't count as `pass=`.
fn has_secret_pairs(v: &str) -> bool {
    let v = v.to_ascii_lowercase();
    ["key=", "password=", "secret=", "accountkey="].iter().any(|p| v.contains(p))
        || ["pwd=", "pass=", "token=", "access_token=", "sig="].iter().any(|p| {
            v.match_indices(p).any(|(i, _)| {
                v[..i].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric())
            })
        })
}

/// Boolean literals (`true` / `false` / `yes` / `no` / `on` / `off`, any
/// case): never a credential, under any key (`TOKEN_REFRESH=false`).
fn is_boolean_value(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off"
    )
}

/// Values that are never credentials under a *weak* sensitive key
/// (`AUTH_ENABLED=true`, `SESSION_TIMEOUT=3600`, `KEY_FILE=/etc/x`):
/// booleans, short integers (≤ 6 digits; longer ones may be PINs / numeric
/// keys), absolute paths.
fn is_benign_value(v: &str) -> bool {
    is_boolean_value(v)
        || (!v.is_empty() && v.len() <= 6 && v.bytes().all(|b| b.is_ascii_digit()))
        || (v.starts_with('/') && !v.contains(char::is_whitespace))
}

/// Flag names (`--api-key`, `--token`, `--auth`, `--pat`, …) whose value is a
/// credential.
fn is_sensitive_flag(flag: &str) -> bool {
    is_sensitive_name(flag)
}

/// Whether an env value must be masked: when the value itself looks like a
/// credential (a long mixed token, a URL with userinfo, or a connection
/// string with secret pairs, see [`has_secret_pairs`]), when its key is a
/// strong credential name (see [`is_strong_sensitive_name`]; anything but a
/// boolean literal, so numeric passwords are masked), or
/// when its key is only weakly sensitive (key / auth / private / session)
/// and the value is not a boolean, integer or absolute path (see
/// [`is_benign_value`]). Benign values (`info`, `8080`, `/usr/local/bin`, …)
/// under ordinary keys are left alone.
fn is_secret_env_value(key: &str, value: &str) -> bool {
    let v = value.trim();
    if v.len() < 4 {
        return false;
    }
    looks_like_token(v)
        || url_has_userinfo(v)
        || has_secret_pairs(v)
        || (is_strong_sensitive_name(key) && !is_boolean_value(v))
        || (is_sensitive_name(key) && !is_benign_value(v))
}

fn url_has_userinfo(v: &str) -> bool {
    v.split_once("://")
        .is_some_and(|(_, rest)| rest.split(['/', '?', '#']).next().is_some_and(|a| a.contains('@')))
}

/// Replace `needle` with [`MASK`] only where it is not part of a larger
/// alphanumeric word (so `info` doesn't hit `information`).
fn replace_bounded(haystack: &str, needle: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
    let mut out = String::with_capacity(haystack.len());
    let mut rest = haystack;
    while let Some(i) = rest.find(needle) {
        let before = rest[..i].chars().next_back();
        let after = rest[i + needle.len()..].chars().next();
        let bounded = !(is_word(before) && is_word(needle.chars().next()))
            && !(is_word(after) && is_word(needle.chars().next_back()));
        out.push_str(&rest[..i]);
        out.push_str(if bounded { MASK } else { needle });
        rest = &rest[i + needle.len()..];
    }
    out.push_str(rest);
    out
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

/// Values of secret-looking command-line arguments (the parts
/// [`mask_secret_args`] would mask): `X` in `--api-key=X` and in `--token X`.
pub fn secret_arg_values(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut take_next = false;
    for arg in args {
        if take_next && !arg.starts_with('-') {
            out.push(arg.as_str());
            take_next = false;
            continue;
        }
        take_next = false;
        if arg.starts_with('-') {
            if let Some((flag, value)) = arg.split_once('=') {
                if is_sensitive_flag(flag) {
                    out.push(value);
                }
            } else if is_sensitive_flag(arg) {
                take_next = true;
            }
        }
    }
    out
}

/// Scrub secrets belonging to `cfg` from a message: the configured URL (raw
/// and with a trailing slash), any other URL in the text, values of
/// sensitive headers (see [`is_sensitive_header`]), the OAuth client secret
/// and, for stdio servers, secret `env` values (see [`is_secret_env_value`])
/// and the values of secret-looking args (see [`secret_arg_values`]). Env
/// and arg values are matched on word boundaries; values shorter than 4
/// characters are left alone (too likely to match unrelated text).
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
    // Stdio: secret env values and secret-arg values, longest first so a
    // value containing another one is masked whole.
    let mut bounded: Vec<&str> = cfg
        .env
        .iter()
        .filter(|(k, v)| is_secret_env_value(k, v))
        .map(|(_, v)| v.trim())
        .chain(secret_arg_values(&cfg.args).into_iter().map(str::trim))
        .filter(|v| v.len() >= 4)
        .collect();
    bounded.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for v in bounded {
        msg = replace_bounded(&msg, v);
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
    fn redact_secrets_scrubs_stdio_env_and_secret_args() {
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            args: ["--api-key=ARGKEY111", "--token", "ARGTOK222", "--port", "8080", "--x=no"]
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            env: [
                ("GITHUB_TOKEN".to_string(), "ENVTOK333".to_string()),
                ("SHORT".to_string(), "ab".to_string()),
            ]
            .into(),
            ..Default::default()
        };
        assert_eq!(secret_arg_values(&cfg.args), vec!["ARGKEY111", "ARGTOK222"]);
        let r = redact_secrets(
            "stderr: using ARGKEY111 / ARGTOK222 / ENVTOK333 on port 8080 x=no ab",
            &cfg,
        );
        for s in ["ARGKEY111", "ARGTOK222", "ENVTOK333"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
        for keep in ["8080", "x=no", " ab"] {
            assert!(r.contains(keep), "over-redacted {keep}: {r}");
        }
    }

    #[test]
    fn benign_env_values_are_not_masked() {
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            env: [
                ("LOG_LEVEL", "info"),
                ("DEBUG", "true"),
                ("PORT", "8080"),
                ("EXTRA_PATH", "/usr/local/bin"),
                ("HOME", "/home/someone"),
                ("NODE_ENV", "production"),
                ("PATH", "/usr/bin:/bin"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let msg = "level info: information about production on port 8080 (true) \
                   in /usr/local/bin and /home/someone with /usr/bin:/bin";
        assert_eq!(redact_secrets(msg, &cfg), msg);
    }

    #[test]
    fn env_values_masked_by_sensitive_key_or_token_shape() {
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            env: [
                ("GITHUB_PAT", "ghp_short1"),
                ("DB_PASSWORD", "hunter22"),
                ("SESSION_ID", "sess9999"),
                ("UPSTREAM", "AbCdEf0123456789XyZw0011"),
                ("PROXY", "http://user:pw9876@proxy.local:3128"),
                ("MY_CREDENTIALS", "credval1"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let msg = "pat=ghp_short1 pw=hunter22 s=sess9999 up=AbCdEf0123456789XyZw0011 \
                   proxy=http://user:pw9876@proxy.local:3128 c=credval1 inside=xxhunter22xx";
        let r = redact_secrets(msg, &cfg);
        for s in ["ghp_short1", "=hunter22 ", "sess9999", "AbCdEf0123456789XyZw0011", "pw9876", "credval1"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
        // Word-boundary matching: not masked inside a larger word.
        assert!(r.contains("xxhunter22xx"), "{r}");
    }

    #[test]
    fn sensitive_names() {
        for n in ["API_KEY", "GITHUB_TOKEN", "GITHUB_PAT", "X_PWD", "AUTH", "BEARER", "DB_PASSWORD",
                  "--auth", "--bearer", "--pat", "--credential", "--credentials", "session_id"] {
            assert!(is_sensitive_name(n), "{n}");
        }
        for n in ["DB_PASS", "SMTP_PASS", "X_PASSPHRASE", "SENTRY_DSN", "DSN", "SSH_PRIVATE",
                  "--pass", "--passphrase"] {
            assert!(is_sensitive_name(n), "{n}");
        }
        for n in ["PATH", "LOG_LEVEL", "PORT", "HOME", "--path", "--port", "DEBUG", "NODE_ENV",
                  "PASSTHROUGH", "BYPASS_CACHE"] {
            assert!(!is_sensitive_name(n), "{n}");
        }
    }

    #[test]
    fn numeric_secrets_under_strong_keys_are_masked() {
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            env: [
                ("DB_PASSWORD", "84731925"),
                ("SMTP_PASS", "123456"),
                ("GITHUB_TOKEN", "false"),
                ("AUTH_ENABLED", "true"),
                ("SESSION_TIMEOUT", "3600"),
                ("KEY_FILE", "/etc/x"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let r = redact_secrets("db=84731925 smtp=123456 auth true timeout 3600 file /etc/x gh false", &cfg);
        for s in ["84731925", "123456"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
        // Booleans are never masked (even under a strong key); short
        // integers and paths only survive under weak keys.
        for s in ["auth true", "timeout 3600", "file /etc/x", "gh false"] {
            assert!(r.contains(s), "over-masked {s}: {r}");
        }
        assert!(is_secret_env_value("DB_PIN_PASS", "1234"), "short integer under strong key");
        assert!(is_secret_env_value("TOKEN_PATH_SECRET", "/run/s"), "path under strong key");
        assert!(is_strong_sensitive_name("DB_PASSWORD") && is_strong_sensitive_name("SMTP_PASS"));
        // Weak key: short integers exempt, long ones (numeric keys) masked.
        assert!(!is_secret_env_value("SESSION_TIMEOUT", "3600"));
        assert!(is_secret_env_value("LICENSE_KEY", "1234567890"));
        for weak in ["AUTH_ENABLED", "SESSION_TIMEOUT", "KEY_FILE", "SSH_PRIVATE"] {
            assert!(is_sensitive_name(weak) && !is_strong_sensitive_name(weak), "{weak}");
        }
        // api_key / access_key are strong: short numeric values are masked too.
        for strong in ["API_KEY", "OPENAI_API_KEY", "--api-key", "apikey", "AWS_ACCESS_KEY_ID", "access.key"] {
            assert!(is_strong_sensitive_name(strong), "{strong}");
        }
        assert!(is_secret_env_value("OPENAI_API_KEY", "123456"));
        assert!(!is_secret_env_value("API_KEY", "false"));
    }

    #[test]
    fn key_pairs_inside_longer_names_are_secret() {
        let sb = "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=n;SharedAccessKey=abc=";
        assert!(has_secret_pairs(sb));
        assert!(has_secret_pairs("ApiKey=xyz123"));
        assert!(!has_secret_pairs("bypass=1"));
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            env: [("SERVICEBUS_CONNECTION_STRING", sb), ("UPSTREAM_OPTS", "ApiKey=xyz123")]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        };
        let r = redact_secrets(&format!("conn={sb} opts=ApiKey=xyz123"), &cfg);
        for s in ["SharedAccessKey=abc", "servicebus.windows.net", "xyz123"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
    }

    #[test]
    fn sensitive_keys_with_benign_values_and_more_secret_pairs() {
        let db = "Server=x;Uid=u;Pwd=secret;";
        let sas = "sv=2020&sig=abc%3D";
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            env: [
                ("AUTH_ENABLED", "true"),
                ("SESSION_TIMEOUT", "3600"),
                ("KEY_FILE", "/etc/x"),
                ("TOKEN_REFRESH", "Off"),
                ("DATABASE_CONNECTION", db),
                ("STORAGE_SAS", sas),
                ("API_KEY", "realkey1"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let msg = format!("auth true timeout 3600 file /etc/x refresh Off db={db} sas={sas} k=realkey1");
        let r = redact_secrets(&msg, &cfg);
        for s in ["auth true", "timeout 3600", "file /etc/x", "refresh Off"] {
            assert!(r.contains(s), "over-masked {s}: {r}");
        }
        for s in ["Pwd=secret", "Uid=u", "sig=abc", "sv=2020", "realkey1"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
        for v in ["a;Pwd=x", "pass=y", "TOKEN=z", "x?access_token=q", "sig=1"] {
            assert!(has_secret_pairs(v), "{v}");
        }
        for v in ["bypass=1", "mode=fast", "/usr/bin", "info"] {
            assert!(!has_secret_pairs(v), "{v}");
        }
    }

    #[test]
    fn env_values_masked_for_pass_keys_and_connection_strings() {
        let conn = "DefaultEndpointsProtocol=https;AccountName=a;AccountKey=abc123==;";
        let cfg = MCPServerConfig {
            command: Some("srv".into()),
            env: [
                ("DB_PASS", "dbpass111"),
                ("SMTP_PASS", "smtppass222"),
                ("X_PASSPHRASE", "phrase333"),
                ("AZURE_STORAGE_CONNECTION_STRING", conn),
                ("LOG_LEVEL", "info"),
                ("DEBUG", "true"),
                ("PORT", "8080"),
                ("PATH", "/usr/bin:/bin"),
                ("EXTRA_PATH", "/usr/local/bin"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let msg = format!(
            "db=dbpass111 smtp=smtppass222 p=phrase333 conn={conn} level info port 8080 \
             debug true in /usr/bin:/bin and /usr/local/bin"
        );
        let r = redact_secrets(&msg, &cfg);
        for s in ["dbpass111", "smtppass222", "phrase333", "abc123", "AccountName", "DefaultEndpointsProtocol"] {
            assert!(!r.contains(s), "leaked {s}: {r}");
        }
        for s in ["level info port 8080", "debug true", "/usr/bin:/bin", "/usr/local/bin"] {
            assert!(r.contains(s), "over-masked {s}: {r}");
        }
        assert!(has_secret_pairs("Server=x;Password=y") && has_secret_pairs("SECRET=z"));
        assert!(!has_secret_pairs("info") && !has_secret_pairs("/usr/bin:/bin"));
    }

    #[test]
    fn replace_bounded_respects_word_boundaries() {
        assert_eq!(replace_bounded("info information xinfo info.", "info"), "••• information xinfo •••.");
        assert_eq!(replace_bounded("a=8080, b=180800", "8080"), "a=•••, b=180800");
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
        assert_eq!(v(&["--auth", "A", "--bearer=B", "--pat", "P", "--credentials", "C"]),
                   vec!["--auth", "***", "--bearer=***", "--pat", "***", "--credentials", "***"]);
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
