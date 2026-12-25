//! Claude Code credential handling: read the store, tell whether the access
//! token is still alive, renew it with the refresh token, and write the rotated
//! pair back.
//!
//! Why this exists: the token Claude Code keeps in its credential store is
//! short-lived (8 h). Before this module, a 401 only made us re-read the same
//! file, so once the token expired the backend stayed broken until Claude Code
//! happened to run again — which never happens on a headless server. Running
//! the same `refresh_token` grant Claude Code runs makes `claude_pro` work
//! unattended, and the write-back keeps the store consistent for Claude Code
//! itself (refresh tokens rotate on every use, so a refresh we do not persist
//! would break the CLI's own login).
//!
//! Token values are never logged; only prefixes, lengths and timings are.

use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};

use crate::error::LlmError;

pub(crate) const PROVIDER: &str = "anthropic_oauth";

/// Claude Code's public OAuth app id. Same value the CLI sends from
/// `cli.js` (`client_id` on `grant_type=refresh_token`); native apps are
/// public clients, so there is no client secret to accompany it.
const CLAUDE_CODE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";

/// Token endpoint Claude Code uses for both the code exchange and refreshes.
/// (`console.anthropic.com` is the retired host and now sits behind a
/// Cloudflare challenge that answers `403 error code: 1010`.)
pub(crate) const OAUTH_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";

/// Renew this far before the stated expiry so a turn never starts on a token
/// that dies mid-response.
const REFRESH_SKEW_MS: u64 = 120_000;

const ACCESS_TOKEN_PREFIX: &str = "sk-ant-oat";
const REFRESH_TOKEN_PREFIX: &str = "sk-ant-ort";

/// A Claude Code OAuth credential pair plus what we need to renew it.
#[derive(Debug, Clone)]
pub(crate) struct ClaudeCredential {
    /// `sk-ant-oat01-…` access token, sent as `Authorization: Bearer`.
    pub(crate) access_token: SecretString,
    /// `sk-ant-ort01-…` refresh token. Absent for tokens that predate the
    /// store format or come from `ANTHROPIC_OAUTH_TOKEN`.
    pub(crate) refresh_token: Option<SecretString>,
    /// Unix milliseconds from the store's `expiresAt` (or `expires_in` of a
    /// refresh response). `None` = unknown, treated as usable.
    pub(crate) expires_at_ms: Option<u64>,
    /// Store file the rotated pair is written back to. `None` when the
    /// credential came from an environment variable or the macOS keychain
    /// (which we read but do not rewrite).
    pub(crate) persist_path: Option<PathBuf>,
}

impl ClaudeCredential {
    /// True when the access token is at (or about to be at) its expiry.
    pub(crate) fn is_expired(&self, now_ms: u64) -> bool {
        match self.expires_at_ms {
            Some(expires_at) => is_expired_at(expires_at, now_ms),
            None => false,
        }
    }

    /// Spend the refresh token for a new pair and persist it.
    ///
    /// Failure modes are all about what the caller can still do:
    /// - no refresh token, or `invalid_grant` (the pair was rotated elsewhere)
    ///   → adopt a fresher credential from the store when one is there;
    /// - transport / unexpected HTTP errors → `SessionRenewalFailed`.
    pub(crate) async fn renew(
        &self,
        client: &reqwest::Client,
    ) -> Result<ClaudeCredential, LlmError> {
        self.renew_at(client, OAUTH_TOKEN_URL).await
    }

    /// [`Self::renew`] with the endpoint passed in, so loopback tests can script
    /// the grant without pointing production code at a test server.
    pub(crate) async fn renew_at(
        &self,
        client: &reqwest::Client,
        token_url: &str,
    ) -> Result<ClaudeCredential, LlmError> {
        let Some(refresh) = self.refresh_token.clone() else {
            return Self::adopt_store_credential(self).ok_or_else(|| LlmError::SessionExpired {
                provider: PROVIDER.to_string(),
            });
        };

        let body = json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh.expose_secret(),
            "client_id": CLAUDE_CODE_CLIENT_ID,
        });

        let response = client
            .post(token_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| LlmError::RequestFailed {
                provider: PROVIDER.to_string(),
                reason: format!("OAuth token refresh request failed: {e}"),
            })?;

        let status = response.status();
        // silent-ok: the body is diagnostic text only; a failed read still
        // leaves the status to classify the failure.
        let text = response.text().await.unwrap_or_default();

        if !status.is_success() {
            // A rotated-out refresh token answers `invalid_grant`; Claude Code
            // may have renewed while we held a stale copy, in which case the
            // store already has a better credential than the failed grant.
            if matches!(status.as_u16(), 400 | 401)
                && is_invalid_grant(&text)
                && let Some(adopted) = Self::adopt_store_credential(self)
            {
                tracing::info!(
                    "Anthropic OAuth refresh token already rotated elsewhere; adopting the store credential"
                );
                return Ok(adopted);
            }
            tracing::warn!(
                status = status.as_u16(),
                body = %crate::truncate_for_preview(&text, 200),
                "Anthropic OAuth token refresh failed"
            );
            return Err(LlmError::SessionRenewalFailed {
                provider: PROVIDER.to_string(),
                reason: format!(
                    "HTTP {}: {}",
                    status.as_u16(),
                    crate::truncate_for_preview(&text, 200)
                ),
            });
        }

        let parsed: Value =
            serde_json::from_str(&text).map_err(|e| LlmError::SessionRenewalFailed {
                provider: PROVIDER.to_string(),
                reason: format!("token response was not JSON: {e}"),
            })?;

        let issued =
            parse_token_response(&parsed).ok_or_else(|| LlmError::SessionRenewalFailed {
                provider: PROVIDER.to_string(),
                reason: "token response carried no `sk-ant-oat` access_token".to_string(),
            })?;

        let renewed = ClaudeCredential {
            persist_path: self.persist_path.clone(),
            refresh_token: issued.refresh_token.or(Some(refresh.clone())),
            ..issued
        };

        if persist(&renewed, Some(refresh.expose_secret())) {
            tracing::info!(
                valid_for_secs = renewed
                    .expires_at_ms
                    .map(|exp| exp.saturating_sub(now_ms()) / 1000),
                store_updated = true,
                "Anthropic OAuth tokens renewed and written back to the Claude Code store"
            );
        } else if renewed.persist_path.is_some() {
            tracing::info!(
                "Anthropic OAuth tokens renewed, but the Claude Code store was left untouched (concurrent rotation or unwritable file)"
            );
        }

        Ok(renewed)
    }

    /// Use a credential from the store when it is newer and usable — the case
    /// where Claude Code (or another Luna worker) renewed while ours was stale.
    fn adopt_store_credential(stale: &ClaudeCredential) -> Option<ClaudeCredential> {
        // Prefer the exact file this credential came from; `load()` is the
        // fallback for tokens that arrived without one (env var, keychain).
        let store = match &stale.persist_path {
            Some(path) => std::fs::read_to_string(path)
                .ok()
                .and_then(|json| parse(&json, Some(path.clone()))),
            None => load(),
        }?;
        if store.access_token.expose_secret() == stale.access_token.expose_secret() {
            return None;
        }
        if store.is_expired(now_ms()) {
            return None;
        }
        Some(store)
    }
}

/// Unix epoch milliseconds, or 0 before 1970 (a clock we can't reason about).
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// True when `expires_at_ms` is at (or within [`REFRESH_SKEW_MS`] of) `now_ms`.
pub(crate) fn is_expired_at(expires_at_ms: u64, now_ms: u64) -> bool {
    expires_at_ms.saturating_sub(REFRESH_SKEW_MS) <= now_ms
}

/// Path to the Claude Code credential file (`$CLAUDE_CONFIG_DIR`, else
/// `~/.claude`, plus `.credentials.json`).
pub(crate) fn credentials_file() -> Option<PathBuf> {
    credentials_file_from(
        std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()),
        dirs::home_dir(),
    )
}

/// Split out so the precedence is testable without touching process env.
fn credentials_file_from(
    config_dir: Option<std::ffi::OsString>,
    home_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    let dir = config_dir
        .map(PathBuf::from)
        .or_else(|| home_dir.map(|home| home.join(".claude")))?;
    Some(dir.join(".credentials.json"))
}

/// Read the credential pair from Claude Code's store.
///
/// macOS prefers the keychain item Claude Code writes, falling back to the
/// file; elsewhere the file is the store. Keychain reads do not carry a
/// persist path — we can rewrite the file but not safely replace a keychain
/// item — so a keychain-sourced token renews in-process only.
pub(crate) fn load() -> Option<ClaudeCredential> {
    if cfg!(target_os = "macos")
        && let Some(json) = read_keychain_json()
        && let Some(credential) = parse(&json, None)
    {
        return Some(credential);
    }
    let path = credentials_file()?;
    let json = std::fs::read_to_string(&path).ok()?;
    parse(&json, Some(path))
}

/// A *usable* (present and unexpired) access token from the store.
///
/// Kept for callers that only need the token; renew-capable callers want
/// [`load`].
pub(crate) fn usable_access_token() -> Option<String> {
    let credential = load()?;
    if credential.is_expired(now_ms()) {
        tracing::debug!("Claude Code store access token is expired; attempting renewal instead");
        return None;
    }
    Some(credential.access_token.expose_secret().to_string())
}

/// Parse a Claude Code credential JSON blob (`{"claudeAiOauth": {…}}`).
pub(crate) fn parse(json_text: &str, persist_path: Option<PathBuf>) -> Option<ClaudeCredential> {
    let root: Value = serde_json::from_str(json_text).ok()?;
    let oauth = root.get("claudeAiOauth")?;
    let access_token = oauth.get("accessToken").and_then(Value::as_str)?;
    if !access_token.starts_with(ACCESS_TOKEN_PREFIX) {
        tracing::debug!("Ignoring credential store token with unexpected prefix");
        return None;
    }
    Some(ClaudeCredential {
        access_token: SecretString::from(access_token.to_string()),
        refresh_token: oauth
            .get("refreshToken")
            .and_then(Value::as_str)
            .filter(|token| token.starts_with(REFRESH_TOKEN_PREFIX))
            .map(|token| SecretString::from(token.to_string())),
        expires_at_ms: oauth.get("expiresAt").and_then(Value::as_u64),
        persist_path,
    })
}

/// Parse a `/v1/oauth/token` response into a credential pair.
///
/// `expires_in` / `refresh_token_expires_in` are relative seconds; they become
/// absolute `expires_at_ms` against `now_ms`.
fn parse_token_response_at(parsed: &Value, now_ms: u64) -> Option<ClaudeCredential> {
    let access_token = parsed
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| token.starts_with(ACCESS_TOKEN_PREFIX))
        .map(|token| SecretString::from(token.to_string()))?;
    let expires_in = parsed.get("expires_in").and_then(Value::as_u64);
    Some(ClaudeCredential {
        access_token,
        refresh_token: parsed
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| token.starts_with(REFRESH_TOKEN_PREFIX))
            .map(|token| SecretString::from(token.to_string())),
        expires_at_ms: expires_in.map(|secs| now_ms.saturating_add(secs.saturating_mul(1000))),
        // The caller decides where (and whether) to persist.
        persist_path: None,
    })
}

fn parse_token_response(parsed: &Value) -> Option<ClaudeCredential> {
    parse_token_response_at(parsed, now_ms())
}

/// Write a renewed pair back to the store, keeping every unrelated field.
///
/// `consumed_refresh` is the refresh token we just spent: when the file now
/// holds a different one, Claude Code renewed behind our back and its copy is
/// newer, so we leave the file alone rather than clobbering it.
///
/// Returns true when the file was updated.
pub(crate) fn persist(credential: &ClaudeCredential, consumed_refresh: Option<&str>) -> bool {
    let Some(path) = &credential.persist_path else {
        return false;
    };
    let Err(err) = try_persist(path, credential, consumed_refresh) else {
        return true;
    };
    tracing::debug!(
        path = %path.display(),
        error = %err,
        "Could not write renewed Anthropic OAuth tokens back to the Claude Code store"
    );
    false
}

fn try_persist(
    path: &Path,
    credential: &ClaudeCredential,
    consumed_refresh: Option<&str>,
) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(path)?;
    let mut root: Value = serde_json::from_str(&existing)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let Some(oauth) = root.get_mut("claudeAiOauth").and_then(Value::as_object_mut) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "no claudeAiOauth object",
        ));
    };

    if let (Some(consumed), Some(current)) = (
        consumed_refresh,
        oauth.get("refreshToken").and_then(Value::as_str),
    ) && current != consumed
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "store holds a different refresh token (renewed by another process)",
        ));
    }

    oauth.insert(
        "accessToken".to_string(),
        json!(credential.access_token.expose_secret()),
    );
    if let Some(refresh) = &credential.refresh_token {
        oauth.insert("refreshToken".to_string(), json!(refresh.expose_secret()));
    }
    if let Some(expires_at_ms) = credential.expires_at_ms {
        oauth.insert("expiresAt".to_string(), json!(expires_at_ms));
    }

    // Atomic replace: the file is 0600 and Claude Code may read it at any time.
    let serialized = serde_json::to_vec(&root)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("credentials.json"),
        std::process::id()
    ));
    std::fs::write(&tmp, serialized)?;
    set_private(&tmp);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn set_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // silent-ok: a permissions failure is not worth losing the write over;
        // the rename below still lands with whatever mode the tmp file had.
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// macOS: `security find-generic-password -s "Claude Code-credentials" -w`.
fn read_keychain_json() -> Option<String> {
    let output = std::process::Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-w",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|s| s.trim().to_string())
}

/// `invalid_grant` is how the endpoint reports a spent or revoked refresh
/// token; the grant error is in `error.error` / `error.message`.
fn is_invalid_grant(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("invalid_grant") || lower.contains("invalid grant")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential(
        access: &str,
        refresh: Option<&str>,
        expires_at_ms: Option<u64>,
    ) -> ClaudeCredential {
        ClaudeCredential {
            access_token: SecretString::from(access.to_string()),
            refresh_token: refresh.map(|r| SecretString::from(r.to_string())),
            expires_at_ms,
            persist_path: None,
        }
    }

    #[test]
    fn parses_the_claude_code_store_shape() {
        let json = r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-abc","refreshToken":"sk-ant-ort01-xyz","expiresAt":1798224412251,"scopes":["user:inference"],"subscriptionType":"pro"}}"#;
        let cred = parse(json, Some(PathBuf::from("/tmp/x.json"))).expect("credential");
        assert_eq!(cred.access_token.expose_secret(), "sk-ant-oat01-abc");
        assert_eq!(
            cred.refresh_token.as_ref().map(|t| t.expose_secret()),
            Some("sk-ant-ort01-xyz")
        );
        assert_eq!(cred.expires_at_ms, Some(1798224412251));
        assert_eq!(cred.persist_path.as_deref(), Some(Path::new("/tmp/x.json")));
    }

    #[test]
    fn rejects_non_oauth_access_tokens() {
        // An API key in the store must not be mistaken for a subscription token.
        let json = r#"{"claudeAiOauth":{"accessToken":"sk-ant-api03-abc"}}"#;
        assert!(parse(json, None).is_none());
        assert!(parse(r#"{"other":1}"#, None).is_none());
        assert!(parse("not json", None).is_none());
    }

    #[test]
    fn ignores_a_malformed_refresh_token() {
        let json =
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-abc","refreshToken":"garbage"}}"#;
        let cred = parse(json, None).expect("credential");
        assert!(cred.refresh_token.is_none());
        assert_eq!(cred.expires_at_ms, None);
    }

    #[test]
    fn expiry_uses_the_skew_window() {
        let now = 1_800_000_000_000;
        let far_future = credential("sk-ant-oat01-a", None, Some(now + 3_600_000));
        assert!(!far_future.is_expired(now), "a token an hour out is usable");

        let inside_skew = credential("sk-ant-oat01-a", None, Some(now + REFRESH_SKEW_MS - 1));
        assert!(
            inside_skew.is_expired(now),
            "renew before the window closes"
        );

        let past = credential("sk-ant-oat01-a", None, Some(now - 1));
        assert!(past.is_expired(now), "the expired pi case");

        assert!(
            !credential("sk-ant-oat01-a", None, None).is_expired(now),
            "unknown expiry is treated as usable"
        );
    }

    #[test]
    fn token_response_expiry_is_absolute() {
        let now = 1_800_000_000_000;
        let parsed: Value = serde_json::from_str(
            r#"{"access_token":"sk-ant-oat01-new","refresh_token":"sk-ant-ort01-rot","expires_in":28800,"refresh_token_expires_in":2379300,"token_type":"Bearer"}"#,
        )
        .expect("fixture json");
        let cred = parse_token_response_at(&parsed, now).expect("credential");
        assert_eq!(cred.access_token.expose_secret(), "sk-ant-oat01-new");
        assert_eq!(cred.expires_at_ms, Some(now + 28_800_000));
        assert_eq!(
            cred.refresh_token.as_ref().map(|t| t.expose_secret()),
            Some("sk-ant-ort01-rot")
        );

        let bad: Value = serde_json::from_str(r#"{"access_token":"sk-ant-api03-x"}"#).unwrap();
        assert!(parse_token_response_at(&bad, now).is_none());
        assert!(parse_token_response_at(&json!({"error": "nope"}), now).is_none());
    }

    #[test]
    fn persist_merges_into_the_store_and_keeps_other_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".credentials.json");
        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-old","refreshToken":"sk-ant-ort01-old","expiresAt":1,"scopes":["user:inference"],"subscriptionType":"pro","accountUuid":"acct"}}"#,
        )
        .expect("seed store");

        let renewed = ClaudeCredential {
            access_token: SecretString::from("sk-ant-oat01-new".to_string()),
            refresh_token: Some(SecretString::from("sk-ant-ort01-new".to_string())),
            expires_at_ms: Some(42),
            persist_path: Some(path.clone()),
        };
        assert!(persist(&renewed, Some("sk-ant-ort01-old")), "write-back");

        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        let oauth = &after["claudeAiOauth"];
        assert_eq!(oauth["accessToken"], "sk-ant-oat01-new");
        assert_eq!(oauth["refreshToken"], "sk-ant-ort01-new");
        assert_eq!(oauth["expiresAt"], 42);
        assert_eq!(oauth["subscriptionType"], "pro", "unrelated fields survive");
        assert_eq!(oauth["accountUuid"], "acct");
        assert_eq!(after.as_object().expect("root").len(), 1);
    }

    #[test]
    fn persist_skips_when_another_process_rotated_the_refresh_token() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".credentials.json");
        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-theirs","refreshToken":"sk-ant-ort01-theirs","expiresAt":99}}"#,
        )
        .expect("seed store");

        let ours = ClaudeCredential {
            access_token: SecretString::from("sk-ant-oat01-mine".to_string()),
            refresh_token: Some(SecretString::from("sk-ant-ort01-mine".to_string())),
            expires_at_ms: Some(50),
            persist_path: Some(path.clone()),
        };
        assert!(!persist(&ours, Some("sk-ant-ort01-mine")), "no clobber");

        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(after["claudeAiOauth"]["accessToken"], "sk-ant-oat01-theirs");
        assert_eq!(after["claudeAiOauth"]["expiresAt"], 99);
    }

    #[test]
    fn persist_is_a_noop_without_a_store_path_or_file() {
        let ours = ClaudeCredential {
            access_token: SecretString::from("sk-ant-oat01-mine".to_string()),
            refresh_token: None,
            expires_at_ms: None,
            persist_path: None,
        };
        assert!(!persist(&ours, None));

        let dir = tempfile::tempdir().expect("tempdir");
        let ours = ClaudeCredential {
            persist_path: Some(dir.path().join("missing.json")),
            ..ours
        };
        assert!(!persist(&ours, None), "a vanished store is not created");
        assert!(!dir.path().join("missing.json").exists());
    }

    #[test]
    fn invalid_grant_detection() {
        assert!(is_invalid_grant(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"invalid_grant: token already used"}}"#
        ));
        assert!(!is_invalid_grant(
            r#"{"error":{"type":"rate_limit_error","message":"Error"}}"#
        ));
    }

    #[test]
    fn credentials_file_prefers_claude_config_dir_over_home() {
        let home = PathBuf::from("/home/dev");
        assert_eq!(
            credentials_file_from(
                Some(std::ffi::OsString::from("/tmp/claude-profile")),
                Some(home.clone())
            )
            .as_deref(),
            Some(Path::new("/tmp/claude-profile/.credentials.json"))
        );
        assert_eq!(
            credentials_file_from(None, Some(home)).as_deref(),
            Some(Path::new("/home/dev/.claude/.credentials.json"))
        );
        assert_eq!(credentials_file_from(None, None), None);
    }
}
