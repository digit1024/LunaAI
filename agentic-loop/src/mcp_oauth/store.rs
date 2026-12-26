//! File-backed OAuth credential store for remote MCP servers.
//!
//! One JSON file (`<data_dir>/cosmic_llm/mcp_tokens.json`, path injected by
//! the root crate) holds, per MCP server name and per authorization server
//! (issuer), the tokens rmcp saved ([`StoredCredentials`]), the client
//! registrations used with that issuer, and display metadata (scopes,
//! expiry, account label). Keying by *server name and issuer* keeps two
//! accounts on one issuer (two server entries) apart, and keeps an account's
//! tokens from being sent to another authorization server.
//!
//! Writes are atomic (temp file + rename) and the file is created with mode
//! 0600 on Unix. All read-modify-write cycles are serialized through one
//! async mutex per store (clones share it). The file is small; plain
//! blocking I/O under that mutex is fine.
//!
//! Nothing in here logs or `Debug`-prints a token or a client secret.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use oauth2::TokenResponse;
use rmcp::transport::auth::{AuthError, CredentialRefreshGuard, CredentialStore, StoredCredentials};
use serde::{Deserialize, Serialize};

/// File format version (bump on incompatible changes).
const FILE_VERSION: u32 = 1;

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A client registration with one authorization server.
#[derive(Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ClientRegistration {
    pub client_id: String,
    /// Issued by DCR for confidential clients. Never persisted for clients
    /// configured in `mcp_config.json` (their secret stays in the config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    /// Authorization server the client is registered with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// `token_endpoint_auth_method` agreed at registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_method: Option<String>,
    /// `dcr`, `config` (pre-registered) or `cimd`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub registered_at: u64,
}

impl std::fmt::Debug for ClientRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientRegistration")
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "***"))
            .field("redirect_uris", &self.redirect_uris)
            .field("issuer", &self.issuer)
            .field("token_endpoint_auth_method", &self.token_endpoint_auth_method)
            .field("source", &self.source)
            .finish()
    }
}

/// Everything stored for one (server, issuer) pair.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct AccountRecord {
    /// Tokens as saved by rmcp (includes the client id and the issuer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<StoredCredentials>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registrations: Vec<ClientRegistration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// Granted scopes (copy of `credentials.granted_scopes`, for display).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Access-token expiry (unix seconds), if the AS reported `expires_in`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub updated_at: u64,
}

impl std::fmt::Debug for AccountRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountRecord")
            .field("credentials", &self.credentials) // rmcp's Debug redacts tokens
            .field("registrations", &self.registrations)
            .field("account_label", &self.account_label)
            .field("scopes", &self.scopes)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl AccountRecord {
    pub fn has_tokens(&self) -> bool {
        self.credentials
            .as_ref()
            .is_some_and(|c| c.token_response.is_some())
    }

    /// The registration matching `client_id`, if any.
    pub fn registration_for_client(&self, client_id: &str) -> Option<&ClientRegistration> {
        self.registrations.iter().find(|r| r.client_id == client_id)
    }

    /// A cached registration usable with `redirect_uri` (registered for it).
    pub fn registration_for_redirect(&self, redirect_uri: &str) -> Option<&ClientRegistration> {
        self.registrations
            .iter()
            .find(|r| r.redirect_uris.iter().any(|u| u == redirect_uri))
    }
}

#[derive(Clone, Serialize, Deserialize, Default, Debug)]
struct ServerEntry {
    /// Issuer whose tokens the connection uses (last successful sign-in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_issuer: Option<String>,
    /// Per issuer.
    #[serde(default)]
    accounts: BTreeMap<String, AccountRecord>,
}

#[derive(Serialize, Deserialize, Default, Debug)]
struct TokenFile {
    #[serde(default)]
    version: u32,
    /// Per MCP server name.
    #[serde(default)]
    servers: BTreeMap<String, ServerEntry>,
}

/// Non-secret summary of a server's stored authorization (for status views).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AuthSummary {
    pub issuer: String,
    pub has_tokens: bool,
    pub account_label: Option<String>,
    pub scopes: Vec<String>,
    pub expires_at: Option<u64>,
}

/// Per-(server, issuer) refresh locks (see
/// [`CredentialStore::acquire_refresh_guard`]).
type RefreshLocks = std::sync::Mutex<std::collections::HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>;

/// File-backed store shared by all servers. Cheap to clone.
#[derive(Clone)]
pub struct FileTokenStore {
    path: Arc<PathBuf>,
    /// Serializes file read-modify-write cycles (held briefly).
    lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes token refreshes per (server, issuer), held across rmcp's
    /// load → token request → save. Separate from `lock`, which rmcp's
    /// `load` / `save` take inside the guarded section.
    refresh_locks: Arc<RefreshLocks>,
}

impl std::fmt::Debug for FileTokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileTokenStore").field("path", &self.path).finish()
    }
}

fn store_err(e: impl std::fmt::Display) -> AuthError {
    AuthError::CredentialStoreError(e.to_string())
}

impl FileTokenStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Arc::new(path.into()),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            refresh_locks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_file(&self) -> Result<TokenFile, AuthError> {
        match std::fs::read(self.path.as_path()) {
            Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(TokenFile::default()),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| store_err(format!("corrupt MCP token file {}: {e}", self.path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TokenFile::default()),
            Err(e) => Err(store_err(format!("reading {}: {e}", self.path.display()))),
        }
    }

    /// Atomic write: temp file in the same directory (mode 0600), fsync,
    /// rename over the target.
    fn write_file(&self, file: &TokenFile) -> Result<(), AuthError> {
        use std::io::Write;
        let path = self.path.as_path();
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(store_err)?;
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("mcp_tokens.json");
        let tmp = dir.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), rand::random::<u32>()));
        let bytes = serde_json::to_vec_pretty(file).map_err(store_err)?;
        let result = (|| {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            return Err(store_err(format!("writing {}: {e}", path.display())));
        }
        Ok(())
    }

    /// Read-modify-write under the store mutex; `f` returns whether to save.
    async fn update<R>(&self, f: impl FnOnce(&mut TokenFile) -> (bool, R)) -> Result<R, AuthError> {
        let _guard = self.lock.lock().await;
        let mut file = self.read_file()?;
        let (changed, out) = f(&mut file);
        if changed {
            file.version = FILE_VERSION;
            self.write_file(&file)?;
        }
        Ok(out)
    }

    async fn read<R>(&self, f: impl FnOnce(&TokenFile) -> R) -> Result<R, AuthError> {
        let _guard = self.lock.lock().await;
        let file = self.read_file()?;
        Ok(f(&file))
    }

    /// Record for `(server, issuer)`; `issuer = None` means the server's
    /// active issuer.
    pub async fn account(&self, server: &str, issuer: Option<&str>) -> Result<Option<AccountRecord>, AuthError> {
        self.read(|file| {
            let entry = file.servers.get(server)?;
            let issuer = issuer.map(str::to_string).or_else(|| entry.active_issuer.clone())?;
            entry.accounts.get(&issuer).cloned()
        })
        .await
    }

    /// Active issuer of `server` (the one whose tokens the connection uses).
    pub async fn active_issuer(&self, server: &str) -> Result<Option<String>, AuthError> {
        self.read(|file| file.servers.get(server).and_then(|e| e.active_issuer.clone())).await
    }

    /// Whether `server` has tokens for its active issuer.
    pub async fn has_tokens(&self, server: &str) -> bool {
        matches!(self.account(server, None).await, Ok(Some(rec)) if rec.has_tokens())
    }

    /// Non-secret summary for the active issuer of `server`.
    pub async fn summary(&self, server: &str) -> Option<AuthSummary> {
        let issuer = self.active_issuer(server).await.ok().flatten()?;
        let rec = self.account(server, Some(&issuer)).await.ok().flatten()?;
        Some(AuthSummary {
            issuer,
            has_tokens: rec.has_tokens(),
            account_label: rec.account_label,
            scopes: rec.scopes,
            expires_at: rec.expires_at,
        })
    }

    /// Store (or replace, by client id) a client registration for
    /// `(server, issuer)`.
    pub async fn save_registration(&self, server: &str, issuer: &str, reg: ClientRegistration) -> Result<(), AuthError> {
        self.update(|file| {
            let rec = file
                .servers
                .entry(server.to_string())
                .or_default()
                .accounts
                .entry(issuer.to_string())
                .or_default();
            rec.registrations.retain(|r| r.client_id != reg.client_id);
            rec.registrations.push(reg);
            rec.updated_at = now_secs();
            (true, ())
        })
        .await
    }

    /// Save rmcp credentials for `(server, issuer)` and make `issuer` the
    /// server's active issuer.
    pub async fn save_credentials(&self, server: &str, issuer: &str, creds: StoredCredentials) -> Result<(), AuthError> {
        self.update(|file| {
            let entry = file.servers.entry(server.to_string()).or_default();
            entry.active_issuer = Some(issuer.to_string());
            let rec = entry.accounts.entry(issuer.to_string()).or_default();
            rec.expires_at = creds.token_response.as_ref().and_then(|t| {
                let received = creds.token_received_at.unwrap_or_else(now_secs);
                t.expires_in().map(|d| received + d.as_secs())
            });
            rec.scopes = creds.granted_scopes.clone();
            rec.credentials = Some(creds);
            rec.updated_at = now_secs();
            (true, ())
        })
        .await
    }

    pub async fn set_account_label(&self, server: &str, issuer: &str, label: Option<String>) -> Result<(), AuthError> {
        self.update(|file| {
            let Some(rec) = file.servers.get_mut(server).and_then(|e| e.accounts.get_mut(issuer)) else {
                return (false, ());
            };
            rec.account_label = label;
            (true, ())
        })
        .await
    }

    /// Drop the tokens of `server` (all issuers, or just `issuer`); client
    /// registrations are kept so the next sign-in reuses them. Returns the
    /// removed credentials (e.g. for revocation).
    pub async fn clear_tokens(&self, server: &str, issuer: Option<&str>) -> Result<Vec<(String, StoredCredentials)>, AuthError> {
        self.update(|file| {
            let Some(entry) = file.servers.get_mut(server) else {
                return (false, Vec::new());
            };
            let mut removed = Vec::new();
            for (iss, rec) in entry.accounts.iter_mut() {
                if issuer.is_some_and(|i| i != iss) {
                    continue;
                }
                if let Some(c) = rec.credentials.take() {
                    removed.push((iss.clone(), c));
                }
                rec.expires_at = None;
                rec.scopes.clear();
                rec.account_label = None;
            }
            (!removed.is_empty(), removed)
        })
        .await
    }

    /// Forget everything stored for `server` (tokens and registrations),
    /// e.g. when it is removed from the config.
    pub async fn remove_server(&self, server: &str) -> Result<(), AuthError> {
        self.update(|file| (file.servers.remove(server).is_some(), ())).await
    }

    /// The refresh lock of `(server, issuer)` (created on first use; the
    /// map holds one small entry per account ever refreshed).
    fn refresh_lock(&self, server: &str, issuer: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = match self.refresh_locks.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        locks
            .entry((server.to_string(), issuer.to_string()))
            .or_default()
            .clone()
    }

    /// rmcp [`CredentialStore`] view on one server's tokens. With
    /// `issuer = None` it follows the server's active issuer; saves go to
    /// the issuer rmcp records in the credentials.
    pub fn credential_store(&self, server: &str, issuer: Option<String>) -> ServerCredentialStore {
        ServerCredentialStore {
            store: self.clone(),
            server: server.to_string(),
            issuer,
        }
    }
}

/// rmcp [`CredentialStore`] bound to one server (and optionally one issuer).
#[derive(Clone, Debug)]
pub struct ServerCredentialStore {
    store: FileTokenStore,
    server: String,
    issuer: Option<String>,
}

#[async_trait]
impl CredentialStore for ServerCredentialStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        Ok(self
            .store
            .account(&self.server, self.issuer.as_deref())
            .await?
            .and_then(|r| r.credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let issuer = credentials
            .issuer
            .clone()
            .or_else(|| self.issuer.clone())
            .ok_or_else(|| store_err("credentials without an issuer"))?;
        self.store.save_credentials(&self.server, &issuer, credentials).await
    }

    /// One refresh at a time per (server, issuer): two connections (e.g. an
    /// old one draining and its replacement) must not both spend the same
    /// rotating refresh token. rmcp holds the guard across load → token
    /// request → save, so the second refresher loads the rotated token.
    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let issuer = match &self.issuer {
            Some(i) => i.clone(),
            None => match self.store.active_issuer(&self.server).await? {
                Some(i) => i,
                None => return Ok(None),
            },
        };
        let guard = self.store.refresh_lock(&self.server, &issuer).lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }

    async fn clear(&self) -> Result<(), AuthError> {
        let issuer = match &self.issuer {
            Some(i) => Some(i.clone()),
            None => self.store.active_issuer(&self.server).await?,
        };
        if let Some(issuer) = issuer {
            self.store.clear_tokens(&self.server, Some(&issuer)).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oauth2::basic::BasicTokenType;
    use oauth2::{AccessToken, RefreshToken, StandardTokenResponse};
    use rmcp::transport::auth::{OAuthTokenResponse, VendorExtraTokenFields};

    fn token(access: &str, expires: u64) -> OAuthTokenResponse {
        let mut t = StandardTokenResponse::new(
            AccessToken::new(access.into()),
            BasicTokenType::Bearer,
            VendorExtraTokenFields::default(),
        );
        t.set_expires_in(Some(&std::time::Duration::from_secs(expires)));
        t.set_refresh_token(Some(RefreshToken::new(format!("r-{access}"))));
        t
    }

    fn creds(client: &str, access: &str, issuer: &str) -> StoredCredentials {
        StoredCredentials::new(client.into(), Some(token(access, 3600)), vec!["read".into()], Some(now_secs()))
            .with_issuer(Some(issuer.into()))
    }

    fn tmp_store() -> (tempfile::TempDir, FileTokenStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = FileTokenStore::new(dir.path().join("sub").join("mcp_tokens.json"));
        (dir, store)
    }

    fn access(c: &StoredCredentials) -> String {
        c.token_response.as_ref().unwrap().access_token().secret().clone()
    }

    #[tokio::test]
    async fn round_trip_through_credential_store() {
        let (_d, store) = tmp_store();
        let cs = store.credential_store("notion", None);
        assert!(cs.load().await.unwrap().is_none());
        cs.save(creds("cid", "AT1", "https://as.example")).await.unwrap();
        // A fresh store instance on the same path sees it.
        let again = FileTokenStore::new(store.path().to_path_buf());
        let loaded = again.credential_store("notion", None).load().await.unwrap().unwrap();
        assert_eq!(loaded.client_id, "cid");
        assert_eq!(access(&loaded), "AT1");
        assert_eq!(loaded.issuer.as_deref(), Some("https://as.example"));
        let sum = again.summary("notion").await.unwrap();
        assert_eq!(sum.issuer, "https://as.example");
        assert!(sum.has_tokens);
        assert_eq!(sum.scopes, vec!["read".to_string()]);
        assert!(sum.expires_at.unwrap() > now_secs());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_is_private_and_written_atomically() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, store) = tmp_store();
        store.credential_store("s", None).save(creds("c", "AT", "https://i")).await.unwrap();
        let mode = std::fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Overwrite keeps 0600 and leaves no temp files behind.
        store.credential_store("s", None).save(creds("c", "AT2", "https://i")).await.unwrap();
        let mode = std::fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir = store.path().parent().unwrap();
        let names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        // A pre-existing file is replaced (rename), not rewritten in place:
        // a hard link to the old inode keeps the old content.
        let link = dir.join("old_link");
        std::fs::hard_link(store.path(), &link).unwrap();
        store.credential_store("s", None).save(creds("c", "AT3", "https://i")).await.unwrap();
        let old = std::fs::read_to_string(&link).unwrap();
        assert!(old.contains("AT2") && !old.contains("AT3"));
        let new = std::fs::read_to_string(store.path()).unwrap();
        assert!(new.contains("AT3"));
    }

    #[tokio::test]
    async fn keys_are_separated_by_server_and_issuer() {
        let (_d, store) = tmp_store();
        // Two servers on the same issuer (two accounts) don't collide.
        store.credential_store("work", None).save(creds("c", "WORK", "https://as")).await.unwrap();
        store.credential_store("home", None).save(creds("c", "HOME", "https://as")).await.unwrap();
        // Same server, second issuer: becomes active, first issuer kept.
        store.credential_store("work", None).save(creds("c2", "WORK2", "https://other")).await.unwrap();
        let get = |s: &'static str, i: Option<&'static str>| {
            let store = store.clone();
            async move { access(&store.credential_store(s, i.map(String::from)).load().await.unwrap().unwrap()) }
        };
        assert_eq!(get("home", None).await, "HOME");
        assert_eq!(get("work", None).await, "WORK2");
        assert_eq!(get("work", Some("https://as")).await, "WORK");
        assert_eq!(get("work", Some("https://other")).await, "WORK2");
        assert!(store.credential_store("work", Some("https://none".into())).load().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn refresh_guard_is_exclusive_per_server_and_issuer() {
        use std::time::Duration;
        let (_d, store) = tmp_store();
        store.credential_store("s", None).save(creds("c", "AT", "https://as")).await.unwrap();
        let a = store.credential_store("s", Some("https://as".into()));
        // A second store instance view on the same account (as a second
        // connection would build) shares the lock through the clone.
        let b = store.clone().credential_store("s", None);
        let held = a.acquire_refresh_guard().await.unwrap().expect("guard");
        let blocked = tokio::time::timeout(Duration::from_millis(100), b.acquire_refresh_guard()).await;
        assert!(blocked.is_err(), "second refresh must wait for the first");
        // Other accounts are independent.
        let other_issuer = store.credential_store("s", Some("https://other".into()));
        let other_server = store.credential_store("t", Some("https://as".into()));
        assert!(tokio::time::timeout(Duration::from_millis(100), other_issuer.acquire_refresh_guard()).await.is_ok());
        assert!(tokio::time::timeout(Duration::from_millis(100), other_server.acquire_refresh_guard()).await.is_ok());
        // The file lock is not held by the guard: load/save still work.
        assert!(tokio::time::timeout(Duration::from_millis(100), b.load()).await.is_ok());
        drop(held);
        let next = tokio::time::timeout(Duration::from_millis(100), b.acquire_refresh_guard()).await;
        assert!(matches!(next, Ok(Ok(Some(_)))), "released guard can be taken");
        // No active issuer, no issuer given: no guard (nothing to refresh).
        assert!(store.credential_store("none", None).acquire_refresh_guard().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn clear_drops_tokens_but_keeps_registrations() {
        let (_d, store) = tmp_store();
        let reg = ClientRegistration {
            client_id: "dcr-1".into(),
            client_secret: Some("SECRET".into()),
            redirect_uris: vec!["http://127.0.0.1:33418/callback".into()],
            issuer: Some("https://as".into()),
            source: "dcr".into(),
            ..Default::default()
        };
        store.save_registration("s", "https://as", reg.clone()).await.unwrap();
        let cs = store.credential_store("s", None);
        cs.save(creds("dcr-1", "AT", "https://as")).await.unwrap();
        assert!(store.has_tokens("s").await);
        cs.clear().await.unwrap();
        assert!(!store.has_tokens("s").await);
        assert!(cs.load().await.unwrap().is_none());
        let rec = store.account("s", Some("https://as")).await.unwrap().unwrap();
        assert_eq!(rec.registration_for_redirect("http://127.0.0.1:33418/callback"), Some(&reg));
        assert!(!format!("{rec:?}").contains("SECRET"));
        store.remove_server("s").await.unwrap();
        assert!(store.account("s", Some("https://as")).await.unwrap().is_none());
    }
}
