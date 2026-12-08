//! Value shapes: what a value looks like, without the value itself.

use serde::{Deserialize, Serialize};

/// Broad category of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShapeKind {
    Url,
    PostgresUrl,
    MysqlUrl,
    RedisUrl,
    MongoUrl,
    Jwt,
    PemPrivateKey,
    PemCertificate,
    Json,
    Base64,
    Hex,
    Uuid,
    Boolean,
    Number,
    Email,
    Secret,
    Text,
    Empty,
}

/// Whether a provider key is a live or a test key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyMode {
    Live,
    Test,
}

/// Description of a value that is safe to put in a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shape {
    /// Broad category.
    pub kind: ShapeKind,
    /// Provider that issued the value, when a secret rule matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Live or test key, when the provider distinguishes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<KeyMode>,
    /// Length of the value in characters.
    pub length: usize,
    /// Whether the variable is exposed to client code.
    pub public: bool,
    /// Host of a URL value, never with credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Expiry of a JWT or certificate, as an ISO 8601 string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_use_report_names() {
        let kind = serde_json::to_string(&ShapeKind::PemPrivateKey).unwrap();
        assert_eq!(kind, "\"pem-private-key\"");
    }
}
