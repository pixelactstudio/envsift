//! Errors of the crypto crate. Messages never contain secret values.

use std::io;

/// Result type of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong while looking up keys, encrypting, decrypting or signing.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The text is not a valid GitHub username.
    #[error("`{0}` is not a valid GitHub username")]
    InvalidUsername(String),
    /// GitHub has no user with this name.
    #[error("GitHub user `{0}` was not found")]
    UserNotFound(String),
    /// The HTTP request failed or GitHub answered with an error.
    #[error("GitHub request failed: {0}")]
    Http(String),
    /// GitHub answered with something this crate does not understand.
    #[error("unexpected answer from GitHub: {0}")]
    BadResponse(String),
    /// The user has no key envsift can encrypt to.
    #[error(
        "`{0}` has no key on GitHub that envsift can encrypt to (ssh-ed25519, ssh-rsa, or an \
         envsift key in a public gist). Ask them to run `envsift key publish`"
    )]
    NoKeys(String),
    /// A public key could not be parsed.
    #[error("invalid public key: {0}")]
    InvalidKey(String),
    /// Encryption needs at least one recipient.
    #[error("there is nobody to encrypt to")]
    NoRecipients,
    /// age refused to encrypt.
    #[error("encryption failed: {0}")]
    Encrypt(String),
    /// The ciphertext is damaged or was changed.
    #[error("decryption failed: {0}")]
    Decrypt(String),
    /// None of the identities can decrypt the payload.
    #[error("none of your keys can decrypt this")]
    NoMatchingKey,
    /// A private key or identity file could not be used.
    #[error("cannot use {path}: {reason}")]
    InvalidIdentity {
        /// File or label of the identity.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
    /// Signing failed.
    #[error("signing failed: {0}")]
    Sign(String),
    /// A signature could not be parsed or does not match.
    #[error("invalid signature: {0}")]
    InvalidSignature(String),
    /// A link or `.envsift` file is malformed.
    #[error("invalid payload: {0}")]
    InvalidPayload(String),
    /// A team mode file is malformed.
    #[error("invalid team file {file}: {reason}")]
    InvalidTeamFile {
        /// Path of the file, relative to the project.
        file: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A team operation is not possible in the current state.
    #[error("{0}")]
    Team(String),
    /// A file system error.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// Wraps an I/O error with a short description of what failed.
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Stable error code for telemetry. Never contains user data.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidUsername(_) => "invalid_username",
            Self::UserNotFound(_) => "github_user_not_found",
            Self::Http(_) | Self::BadResponse(_) => "github",
            Self::NoKeys(_) => "no_keys",
            Self::InvalidKey(_) => "invalid_key",
            Self::NoRecipients => "no_recipients",
            Self::Encrypt(_) => "encrypt",
            Self::Decrypt(_) => "decrypt",
            Self::NoMatchingKey => "no_matching_key",
            Self::InvalidIdentity { .. } => "identity",
            Self::Sign(_) => "sign",
            Self::InvalidSignature(_) => "signature",
            Self::InvalidPayload(_) => "payload",
            Self::InvalidTeamFile { .. } => "team_file",
            Self::Team(_) => "team",
            Self::Io { .. } => "io",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_stable_codes() {
        assert_eq!(Error::NoMatchingKey.kind(), "no_matching_key");
        let error = Error::io("reading .env", io::Error::other("boom"));
        assert_eq!(error.kind(), "io");
        assert_eq!(error.to_string(), "reading .env: boom");
    }
}
