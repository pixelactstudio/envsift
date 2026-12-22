//! Value shapes: what a value looks like, without the value itself.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use crate::loader::Values;
use crate::rules::{Severity, rules};
use crate::scrub::is_sensitive;
use crate::time::iso_from_unix;

/// Shortest hex or base64 string that counts as an encoded value rather than text.
const MIN_ENCODED_LEN: usize = 16;

/// Shortest value that counts as a secret when only the name says so.
const MIN_SECRET_LEN: usize = 8;

/// Broad category of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

impl ShapeKind {
    /// Kebab-case name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::PostgresUrl => "postgres-url",
            Self::MysqlUrl => "mysql-url",
            Self::RedisUrl => "redis-url",
            Self::MongoUrl => "mongo-url",
            Self::Jwt => "jwt",
            Self::PemPrivateKey => "pem-private-key",
            Self::PemCertificate => "pem-certificate",
            Self::Json => "json",
            Self::Base64 => "base64",
            Self::Hex => "hex",
            Self::Uuid => "uuid",
            Self::Boolean => "boolean",
            Self::Number => "number",
            Self::Email => "email",
            Self::Secret => "secret",
            Self::Text => "text",
            Self::Empty => "empty",
        }
    }

    /// Whether the kind is an encoded blob that becomes `secret` when a rule or name says so.
    fn is_opaque(self) -> bool {
        matches!(self, Self::Text | Self::Base64 | Self::Hex)
    }
}

/// Whether a provider key is a live or a test key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyMode {
    Live,
    Test,
}

/// Stands in for a value in an env file, for programs in the lock of `envsift agent run`.
pub const HIDDEN_VALUE: &str = "hidden-by-envsift";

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
    /// Whether this is only [`HIDDEN_VALUE`]. Then nothing else here says anything.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

impl Shape {
    fn new(kind: ShapeKind, length: usize, public: bool) -> Self {
        Self {
            kind,
            provider: None,
            mode: None,
            length,
            public,
            host: None,
            expires_at: None,
            hidden: false,
        }
    }
}

/// Describes the value of the variable `name` without revealing it.
pub fn shape(name: &str, value: &str) -> Shape {
    let rules = rules();
    let public = rules.public_prefix(name).is_some();
    let length = value.chars().count();
    if value.is_empty() {
        return Shape::new(ShapeKind::Empty, length, public);
    }
    if value == HIDDEN_VALUE {
        return Shape {
            hidden: true,
            ..Shape::new(ShapeKind::Text, length, public)
        };
    }

    let mut shape = structural_shape(value, length, public);
    if let Some(rule) = rules.provider_rule(name, value) {
        shape.provider = Some(rule.provider.clone());
        shape.mode = rule.mode;
        if shape.kind.is_opaque() && rule.severity != Severity::Info {
            shape.kind = ShapeKind::Secret;
        }
    } else if shape.kind.is_opaque()
        && rules.is_secret_name(name)
        && length >= MIN_SECRET_LEN
        && !value.contains(char::is_whitespace)
    {
        shape.kind = ShapeKind::Secret;
    }
    shape
}

/// [`shape`] of one of the `values` that a program gets. Leaves out a host with the secret of
/// another one in it, as in `http://${API_KEY}/`.
pub fn shape_among(name: &str, value: &str, values: &Values) -> Shape {
    let mut found = shape(name, value);
    let is_secret = |host: &String| {
        values.iter().any(|(other, value)| {
            let secret = value.trim().to_ascii_lowercase();
            other != name && is_sensitive(other, value) && host.contains(&secret)
        })
    };
    if found.host.as_ref().is_some_and(is_secret) {
        found.host = None;
    }
    found
}

fn structural_shape(value: &str, length: usize, public: bool) -> Shape {
    let trimmed = value.trim();
    if trimmed.starts_with("-----BEGIN ") {
        return pem_shape(trimmed, length, public);
    }
    if let Some((kind, host)) = url_shape(trimmed) {
        let mut shape = Shape::new(kind, length, public);
        shape.host = host;
        return shape;
    }
    if let Some(payload) = jwt_payload(trimmed) {
        let mut shape = Shape::new(ShapeKind::Jwt, length, public);
        let expiry = payload.get("exp").and_then(serde_json::Value::as_i64);
        shape.expires_at = expiry.map(iso_from_unix);
        return shape;
    }
    Shape::new(scalar_kind(trimmed), length, public)
}

fn scalar_kind(value: &str) -> ShapeKind {
    let starts_like_json = value.starts_with('{') || value.starts_with('[');
    if starts_like_json && serde_json::from_str::<serde_json::Value>(value).is_ok() {
        ShapeKind::Json
    } else if is_uuid(value) {
        ShapeKind::Uuid
    } else if is_boolean(value) {
        ShapeKind::Boolean
    } else if is_number(value) {
        ShapeKind::Number
    } else if is_email(value) {
        ShapeKind::Email
    } else if is_hex(value) {
        ShapeKind::Hex
    } else if is_base64(value) {
        ShapeKind::Base64
    } else {
        ShapeKind::Text
    }
}

fn pem_shape(pem: &str, length: usize, public: bool) -> Shape {
    if pem.contains("PRIVATE KEY") {
        return Shape::new(ShapeKind::PemPrivateKey, length, public);
    }
    if pem.contains("CERTIFICATE") {
        let mut shape = Shape::new(ShapeKind::PemCertificate, length, public);
        shape.expires_at = certificate_not_after(pem);
        return shape;
    }
    Shape::new(ShapeKind::Text, length, public)
}

/// The kind and host of a URL value. The host never includes credentials or the port.
fn url_shape(value: &str) -> Option<(ShapeKind, Option<String>)> {
    if value.contains(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    let scheme_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let starts_with_letter = scheme.starts_with(|c: char| c.is_ascii_alphabetic());
    if !starts_with_letter || !scheme.chars().all(scheme_char) {
        return None;
    }
    let kind = match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => ShapeKind::PostgresUrl,
        "mysql" | "mysql2" | "mariadb" => ShapeKind::MysqlUrl,
        "redis" | "rediss" => ShapeKind::RedisUrl,
        "mongodb" | "mongodb+srv" => ShapeKind::MongoUrl,
        _ => ShapeKind::Url,
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let hosts = authority.rsplit('@').next().unwrap_or(authority);
    let first = hosts.split(',').next().unwrap_or_default();
    let host = match first.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => first.split(':').next().unwrap_or_default(),
    };
    let host = (!host.is_empty()).then(|| host.to_ascii_lowercase());
    Some((kind, host))
}

/// The decoded payload of a JWT, when `token` is one.
pub(crate) fn jwt_payload(token: &str) -> Option<serde_json::Value> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(_signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if !header.starts_with("eyJ") {
        return None;
    }
    let header = decode_json_segment(header)?;
    if !header.is_object() {
        return None;
    }
    let payload = decode_json_segment(payload)?;
    payload.is_object().then_some(payload)
}

fn decode_json_segment(segment: &str) -> Option<serde_json::Value> {
    let bytes = URL_SAFE_NO_PAD.decode(segment.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// `notAfter` of the first certificate in a PEM bundle.
fn certificate_not_after(pem: &str) -> Option<String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let start = pem.find(BEGIN)? + BEGIN.len();
    let end = start + pem[start..].find(END)?;
    let encoded: String = pem[start..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let der = STANDARD.decode(encoded).ok()?;
    der::certificate_not_after(&der)
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn is_boolean(value: &str) -> bool {
    ["true", "false", "yes", "no", "on", "off"]
        .iter()
        .any(|word| word.eq_ignore_ascii_case(value))
}

fn is_number(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    all_digits(whole) && all_digits(fraction)
}

fn is_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let Some((_, top_level)) = domain.rsplit_once('.') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && !value.contains(char::is_whitespace)
        && top_level.len() >= 2
        && top_level.chars().all(|c| c.is_ascii_alphabetic())
}

fn is_hex(value: &str) -> bool {
    value.len() >= MIN_ENCODED_LEN && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_base64(value: &str) -> bool {
    let body = value.trim_end_matches('=');
    let padding = value.len() - body.len();
    let alphabet = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_');
    let has_upper = body.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = body.bytes().any(|b| b.is_ascii_lowercase());
    let has_digit = body.bytes().any(|b| b.is_ascii_digit());
    let classes = [has_upper, has_lower, has_digit]
        .iter()
        .filter(|present| **present)
        .count();
    body.len() >= MIN_ENCODED_LEN
        && padding <= 2
        && (padding == 0 || value.len() % 4 == 0)
        && body.bytes().all(alphabet)
        && classes >= 2
}

/// Just enough DER to read the validity of an X.509 certificate.
mod der {
    const SEQUENCE: u8 = 0x30;
    const EXPLICIT_VERSION: u8 = 0xa0;
    const UTC_TIME: u8 = 0x17;
    const GENERALIZED_TIME: u8 = 0x18;

    /// One tag-length-value item: `(tag, content, rest)`.
    fn read(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, rest) = input.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (length, rest) = if first < 0x80 {
            (usize::from(first), rest)
        } else {
            let count = usize::from(first & 0x7f);
            if count == 0 || count > 4 || rest.len() < count {
                return None;
            }
            let (bytes, rest) = rest.split_at(count);
            let length = bytes
                .iter()
                .fold(0_usize, |length, byte| (length << 8) | usize::from(*byte));
            (length, rest)
        };
        if rest.len() < length {
            return None;
        }
        let (content, rest) = rest.split_at(length);
        Some((tag, content, rest))
    }

    fn sequence(input: &[u8]) -> Option<&[u8]> {
        let (tag, content, _) = read(input)?;
        (tag == SEQUENCE).then_some(content)
    }

    fn skip(input: &[u8]) -> Option<&[u8]> {
        read(input).map(|(_, _, rest)| rest)
    }

    /// `tbsCertificate.validity.notAfter` as an ISO 8601 string.
    pub(super) fn certificate_not_after(der: &[u8]) -> Option<String> {
        let certificate = sequence(der)?;
        let tbs = sequence(certificate)?;
        let (tag, _, after_version) = read(tbs)?;
        let fields = if tag == EXPLICIT_VERSION {
            after_version
        } else {
            tbs
        };
        let after_serial = skip(fields)?;
        let after_signature = skip(after_serial)?;
        let after_issuer = skip(after_signature)?;
        let validity = sequence(after_issuer)?;
        let after_not_before = skip(validity)?;
        let (tag, time, _) = read(after_not_before)?;
        let text = std::str::from_utf8(time).ok()?;
        match tag {
            UTC_TIME => utc_time(text),
            GENERALIZED_TIME => generalized_time(text),
            _ => None,
        }
    }

    /// `YYMMDDHHMMSSZ`. Years below 50 are 20xx, as RFC 5280 says.
    fn utc_time(text: &str) -> Option<String> {
        let digits = text.strip_suffix('Z')?;
        if digits.len() != 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let short_year: u32 = digits[..2].parse().ok()?;
        let year = if short_year >= 50 {
            1900 + short_year
        } else {
            2000 + short_year
        };
        Some(format!("{year:04}{}", iso_rest(&digits[2..])))
    }

    /// `YYYYMMDDHHMMSS[.fff]Z`.
    fn generalized_time(text: &str) -> Option<String> {
        let digits = text.strip_suffix('Z')?;
        let digits = digits.split('.').next().unwrap_or_default();
        if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(format!("{}{}", &digits[..4], iso_rest(&digits[4..])))
    }

    /// `MMDDHHMMSS` to `-MM-DDTHH:MM:SSZ`.
    fn iso_rest(digits: &str) -> String {
        format!(
            "-{}-{}T{}:{}:{}Z",
            &digits[..2],
            &digits[2..4],
            &digits[4..6],
            &digits[6..8],
            &digits[8..10]
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroizing;

    #[test]
    fn a_host_made_of_a_secret_stays_out() {
        let pairs = [
            ("API_KEY", "a1B2c3D4e5F6"),
            ("DB_HOST", "db.example.com"),
            ("DB_URL", "postgres://app@db.example.com/app"),
            ("NOTE", "http://a1B2c3D4e5F6.example.com/"),
        ];
        let value = |(name, value): (&str, &str)| (name.to_owned(), Zeroizing::new(value.into()));
        let values: Values = pairs.into_iter().map(value).collect();
        let host = |name: &str| shape_among(name, &values[name], &values).host;
        assert_eq!(host("DB_URL").as_deref(), Some("db.example.com"));
        assert_eq!(host("NOTE"), None);
    }

    fn token(payload: &str) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(payload);
        format!("{header}.{body}.signature-part")
    }

    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag, u8::try_from(content.len()).unwrap()];
        out.extend_from_slice(content);
        out
    }

    fn certificate(not_after: &[u8], tag: u8) -> String {
        let validity = [tlv(0x17, b"200101000000Z"), tlv(tag, not_after)].concat();
        let tbs = [
            tlv(0xa0, &tlv(0x02, &[2])),
            tlv(0x02, &[1]),
            tlv(0x30, &[]),
            tlv(0x30, &[]),
            tlv(0x30, &validity),
        ]
        .concat();
        let der = tlv(0x30, &tlv(0x30, &tbs));
        let label = "CERTIFICATE";
        let body = STANDARD.encode(der);
        format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
    }

    #[test]
    fn kinds_use_report_names() {
        let kind = serde_json::to_string(&ShapeKind::PemPrivateKey).unwrap();
        assert_eq!(kind, "\"pem-private-key\"");
        assert_eq!(ShapeKind::PostgresUrl.as_str(), "postgres-url");
    }

    #[test]
    fn describes_scalars() {
        assert_eq!(shape("EMPTY", "").kind, ShapeKind::Empty);
        assert_eq!(shape("PORT", "3000").kind, ShapeKind::Number);
        assert_eq!(shape("RATIO", "-0.5").kind, ShapeKind::Number);
        assert_eq!(shape("DEBUG", "TRUE").kind, ShapeKind::Boolean);
        assert_eq!(shape("FROM", "team@example.test").kind, ShapeKind::Email);
        assert_eq!(shape("NAME", "my app").kind, ShapeKind::Text);
        assert_eq!(shape("CONFIG", r#"{"a": 1}"#).kind, ShapeKind::Json);
        let uuid = "123e4567-e89b-12d3-a456-426614174000";
        assert_eq!(shape("ID", uuid).kind, ShapeKind::Uuid);
        assert_eq!(shape("HASH", "0123456789abcdef0123").kind, ShapeKind::Hex);
        let base64 = "QmFzZTY0RW5jb2RlZFZhbHVlMTIz";
        assert_eq!(shape("BLOB", base64).kind, ShapeKind::Base64);
        assert_eq!(shape("SHORT", "abc").length, 3);
    }

    #[test]
    fn describes_urls_without_credentials() {
        let url = format!("postgres://app:{}@db.example.test:5432/app", "pw");
        let postgres = shape("DATABASE_URL", &url);
        assert_eq!(postgres.kind, ShapeKind::PostgresUrl);
        assert_eq!(postgres.host.as_deref(), Some("db.example.test"));
        assert_eq!(postgres.provider, None);

        let redis = shape("REDIS_URL", "rediss://cache.example.test");
        assert_eq!(redis.kind, ShapeKind::RedisUrl);
        let mongo = shape("MONGO_URL", "mongodb+srv://h1.example.test,h2/db");
        assert_eq!(mongo.kind, ShapeKind::MongoUrl);
        assert_eq!(mongo.host.as_deref(), Some("h1.example.test"));
        let ipv6 = shape("API", "http://[::1]:8080/path");
        assert_eq!(ipv6.kind, ShapeKind::Url);
        assert_eq!(ipv6.host.as_deref(), Some("::1"));
        assert_eq!(shape("FILE", "file:///tmp/x").host, None);
    }

    #[test]
    fn detects_providers_and_modes() {
        let key = format!("sk_live_{}", "a".repeat(20));
        let stripe = shape("STRIPE_SECRET_KEY", &key);
        assert_eq!(stripe.kind, ShapeKind::Secret);
        assert_eq!(stripe.provider.as_deref(), Some("Stripe"));
        assert_eq!(stripe.mode, Some(KeyMode::Live));

        let publishable = format!("pk_test_{}", "b".repeat(20));
        let public = shape("NEXT_PUBLIC_STRIPE_KEY", &publishable);
        assert!(public.public);
        assert_eq!(public.kind, ShapeKind::Text);
        assert_eq!(public.mode, Some(KeyMode::Test));
    }

    #[test]
    fn secret_names_make_opaque_values_secret() {
        let value = "abc".repeat(4);
        assert_eq!(shape("SESSION_SECRET", &value).kind, ShapeKind::Secret);
        assert_eq!(shape("SESSION_SECRET", "abc").kind, ShapeKind::Text);
        assert_eq!(shape("SESSION_NAME", &value).kind, ShapeKind::Text);
    }

    #[test]
    fn reads_jwt_expiry() {
        let jwt = shape("TOKEN", &token(r#"{"sub":"1","exp":1893456000}"#));
        assert_eq!(jwt.kind, ShapeKind::Jwt);
        assert_eq!(jwt.expires_at.as_deref(), Some("2030-01-01T00:00:00Z"));
        let no_exp = shape("TOKEN", &token(r#"{"sub":"1"}"#));
        assert_eq!(no_exp.kind, ShapeKind::Jwt);
        assert_eq!(no_exp.expires_at, None);
        assert!(jwt_payload("eyJ.not-base64!.x").is_none());
        assert!(jwt_payload("a.b").is_none());
    }

    #[test]
    fn reads_certificate_expiry() {
        let utc = certificate(b"300101000000Z", 0x17);
        let cert = shape("TLS_CERT", &utc);
        assert_eq!(cert.kind, ShapeKind::PemCertificate);
        assert_eq!(cert.expires_at.as_deref(), Some("2030-01-01T00:00:00Z"));

        let generalized = certificate(b"20491231235959Z", 0x18);
        let cert = shape("TLS_CERT", &generalized);
        assert_eq!(cert.expires_at.as_deref(), Some("2049-12-31T23:59:59Z"));

        let broken = "-----BEGIN CERTIFICATE-----\nnot base64\n-----END CERTIFICATE-----";
        assert_eq!(shape("TLS_CERT", broken).expires_at, None);
    }

    #[test]
    fn recognises_private_keys() {
        let label = "PRIVATE KEY";
        let pem = format!("-----BEGIN {label}-----\nabc\n-----END {label}-----");
        let key = shape("KEY", &pem);
        assert_eq!(key.kind, ShapeKind::PemPrivateKey);
        assert_eq!(key.provider, None);
    }
}
