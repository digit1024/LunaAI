//! Minimal stub of the parts of `ironclaw_secrets::placeholder` that the
//! vendored `leak_detector` tests use. Upstream: ironclaw
//! `substrates/ironclaw_secrets/src/placeholder.rs` (MIT OR Apache-2.0).
//! Constants and validation copied verbatim; the full crate (crypto/keychain
//! broker) is deliberately not vendored.

pub const CREDENTIAL_PLACEHOLDER_PREFIX: &str = "icsbx_";

pub const CREDENTIAL_PLACEHOLDER_SUFFIX_LEN: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub enum CredentialBrokerError {
    InvalidPlaceholderToken { reason: String },
}

impl std::fmt::Display for CredentialBrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPlaceholderToken { reason } => {
                write!(f, "invalid credential placeholder token: {reason}")
            }
        }
    }
}

impl std::error::Error for CredentialBrokerError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialPlaceholderToken(String);

impl CredentialPlaceholderToken {
    fn validate(value: &str) -> Result<(), CredentialBrokerError> {
        let Some(suffix) = value.strip_prefix(CREDENTIAL_PLACEHOLDER_PREFIX) else {
            return Err(CredentialBrokerError::InvalidPlaceholderToken {
                reason: format!("must start with '{CREDENTIAL_PLACEHOLDER_PREFIX}'"),
            });
        };
        if suffix.chars().count() != CREDENTIAL_PLACEHOLDER_SUFFIX_LEN
            || !suffix
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
        {
            return Err(CredentialBrokerError::InvalidPlaceholderToken {
                reason: format!(
                    "must be '{CREDENTIAL_PLACEHOLDER_PREFIX}' followed by exactly {} ASCII alphanumeric characters",
                    CREDENTIAL_PLACEHOLDER_SUFFIX_LEN
                ),
            });
        }
        Ok(())
    }

    /// Parses a placeholder token received from the sandbox side (e.g. off an
    /// outbound request), rejecting anything that does not carry the fixed
    /// prefix.
    pub fn parse(value: impl Into<String>) -> Result<Self, CredentialBrokerError> {
        let value = value.into();
        Self::validate(&value)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl TryFrom<String> for CredentialPlaceholderToken {
    type Error = CredentialBrokerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        CredentialPlaceholderToken::parse(value)
    }
}

impl std::fmt::Display for CredentialPlaceholderToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AsRef<str> for CredentialPlaceholderToken {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
