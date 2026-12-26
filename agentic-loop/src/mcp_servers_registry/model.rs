#[derive(Debug, Clone, PartialEq)]
pub enum ServerStatus {
    Connected,
    Failed(String), // error message
    /// Present in config with `"disabled": true`; never connected or retried.
    Disabled,
    /// Remote server that requires an OAuth sign-in (no usable token).
    /// Not failed, not retried in the background.
    NeedsAuth,
    /// An OAuth sign-in flow is in progress for this server.
    Authorizing,
    /// The OAuth session was rejected (refresh rejected / token revoked).
    /// Cached tools stay listed; calls fail with "authorization required".
    /// Not retried in the background.
    AuthExpired,
}

pub struct ServerWithStatus {
    pub server_name: String,
    pub server_status: ServerStatus,
}

/// OAuth-related state of a server that is not (usably) connected.
#[derive(Debug, Clone, PartialEq)]
pub enum AuthState {
    /// Needs a sign-in. `challenge` is the server's raw `WWW-Authenticate`
    /// header (resource_metadata URL / scope), when it sent one.
    NeedsAuth { challenge: Option<String> },
    /// Tokens existed but were rejected.
    AuthExpired { challenge: Option<String> },
    /// A sign-in flow is running.
    Authorizing,
}

impl AuthState {
    pub fn challenge(&self) -> Option<&str> {
        match self {
            Self::NeedsAuth { challenge } | Self::AuthExpired { challenge } => challenge.as_deref(),
            Self::Authorizing => None,
        }
    }
}
