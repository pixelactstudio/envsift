//! What to hide: secrets, not configuration.
//!
//! Hiding `development` or `http://localhost:3000` makes output useless and protects nothing.
//! [`secrets_in`] looks at the name and the value of a variable and returns the texts that must
//! not be printed: the value, and secrets inside it such as the password of a database URL.
//! When the name says "secret" and the value does not clearly say otherwise, it is hidden.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::Value;

use super::MIN_SECRET_LEN;
use super::forms::{is_generated, is_uuid, tokens};
use crate::parser::key_block;
use crate::rules::rules;

/// Passwords and words from local setups. They are not secret, and hiding them would remove
/// ordinary words from the output.
const COMMON_VALUES: &[&str] = &[
    "postgres",
    "postgresql",
    "mysql",
    "mariadb",
    "mongodb",
    "rabbitmq",
    "minioadmin",
    "localhost",
    "username",
    "development",
    "production",
    "staging",
    "testing",
    "preview",
    "enabled",
    "disabled",
];

/// Ends of a name part that mean "this is a secret", besides the shared rules. They also match
/// `dbPassword` and `PGPASSWORD`.
const SECRET_ENDINGS: &[&str] = &[
    "PASSWORD",
    "PASSWORDS",
    "PASSWD",
    "PASSPHRASE",
    "PASSCODE",
    "SECRET",
    "SECRETS",
    "TOKEN",
    "APIKEY",
    "CREDENTIAL",
    "CREDENTIALS",
    "MNEMONIC",
];
/// Whole name parts that mean the same.
const SECRET_PARTS: &[&str] = &["PASS", "PWD", "PIN"];
/// Name parts that often, but not always, mean a secret (`APP_KEY`, but also `CACHE_KEY`).
const HINT_PARTS: &[&str] = &["KEY", "KEYS", "SALT", "SEED", "DSN", "HASH"];
/// Last name parts that describe a secret instead of holding it, such as `TOKEN_TTL`.
const DESCRIBING_PARTS: &[&str] = &[
    "ALG",
    "ALGORITHM",
    "AUDIENCE",
    "BUCKET",
    "COUNT",
    "DAYS",
    "DIR",
    "DISABLED",
    "DOMAIN",
    "EMAIL",
    "ENABLED",
    "ENCODING",
    "ENDPOINT",
    "EXPIRATION",
    "EXPIRES",
    "EXPIRY",
    "FILE",
    "FORMAT",
    "HEADER",
    "HOST",
    "HOURS",
    "ID",
    "IN",
    "INTERVAL",
    "ISSUER",
    "LENGTH",
    "LIMIT",
    "MAX",
    "MIN",
    "MINUTES",
    "MODE",
    "MS",
    "NAME",
    "PATH",
    "PORT",
    "PREFIX",
    "PROVIDER",
    "REGION",
    "REQUIRED",
    "ROUNDS",
    "SECONDS",
    "SIZE",
    "SUFFIX",
    "TIMEOUT",
    "TTL",
    "TYPE",
    "URI",
    "URL",
    "USER",
    "USERNAME",
    "VERSION",
];

/// How deep secrets are looked for inside values (JSON in base64 in a variable, for example).
const MAX_DEPTH: usize = 3;

/// What a variable name says about its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameSays {
    Secret,
    Maybe,
    Nothing,
}

/// The texts to hide for one variable: nothing for configuration, else the value first and then
/// the secrets inside it.
pub fn secrets_in(name: &str, value: &str) -> Vec<String> {
    let mut found = Vec::new();
    collect(name, value, 0, &mut found);
    found
}

/// Whether the value of `name` is a secret rather than configuration.
pub fn is_sensitive(name: &str, value: &str) -> bool {
    let value = value.trim();
    if value.len() < MIN_SECRET_LEN || is_common(value) {
        return false;
    }
    if let Some(url) = Url::parse(value) {
        return url.holds_secret(name);
    }
    let rules = rules();
    if rules.is_secret_value(name, value) {
        return true;
    }
    // Keys that are public by design, such as `pk_live_...`.
    let public = rules
        .find_named(name, value)
        .iter()
        .any(|found| found.end - found.start == value.len());
    if public {
        return false;
    }
    match name_says(name) {
        NameSays::Secret => !is_path(value),
        _ if rules.public_prefix(name).is_some() => false,
        NameSays::Maybe if !is_path(value) && !is_wordy(value) => true,
        _ => {
            fields(value).any(|(key, value)| is_sensitive(&key, &value))
                || tokens(value).any(is_generated)
        }
    }
}

/// Whether the name alone says that the value is a secret, for example `SMTP_PASS`.
pub fn is_secret_name(name: &str) -> bool {
    name_says(name) == NameSays::Secret
}

fn collect(name: &str, value: &str, depth: usize, found: &mut Vec<String>) {
    let value = value.trim();
    if depth >= MAX_DEPTH || !is_sensitive(name, value) {
        return;
    }
    if found.iter().any(|known| known == value) {
        return;
    }
    found.push(value.to_owned());
    if let Some(url) = Url::parse(value) {
        found.extend(url.secrets());
        return;
    }
    // Each line of a key on its own, because output can have only some of them.
    let lines = key_block::body(value).into_iter().flatten();
    found.extend(lines.map(str::to_owned));
    for (key, value) in fields(value) {
        collect(&key, &value, depth + 1, found);
    }
    let secret_list = name_says(name) == NameSays::Secret;
    for item in value.split([',', ';', ' ', '\t', '\n', '\r', '"', '\'']) {
        if let Some(url) = Url::parse(item) {
            found.extend(url.secrets());
            continue;
        }
        let long_enough = item.len() >= MIN_SECRET_LEN && item.len() < value.len();
        // `KEYS=one,two`: each item. Words of a passphrase are not secrets on their own.
        let listed = secret_list && value.contains(',') && !value.contains(' ');
        if long_enough && !is_common(item) && (listed || tokens(item).any(is_generated)) {
            found.push(item.to_owned());
        }
    }
    if let Some(decoded) = decode_base64(value) {
        // `user:password` for basic authentication: the password on its own too.
        if let Some((_, password)) = decoded.split_once(':') {
            if password.len() >= MIN_SECRET_LEN && !is_common(password) {
                found.push(password.to_owned());
            }
        }
        for (key, value) in fields(&decoded) {
            collect(&key, &value, depth + 1, found);
        }
        found.push(decoded);
    }
}

fn is_common(value: &str) -> bool {
    rules().is_weak_value(value)
        || COMMON_VALUES
            .iter()
            .any(|common| common.eq_ignore_ascii_case(value))
}

fn name_says(name: &str) -> NameSays {
    let upper = name.to_ascii_uppercase();
    if matches!(upper.as_str(), "PWD" | "OLDPWD") {
        return NameSays::Nothing;
    }
    let parts: Vec<&str> = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let describes = parts
        .last()
        .is_some_and(|last| parts.len() > 1 && DESCRIBING_PARTS.contains(last));
    if describes {
        return NameSays::Nothing;
    }
    let secret = rules().is_secret_name(name)
        || parts.iter().any(|part| {
            SECRET_PARTS.contains(part) || SECRET_ENDINGS.iter().any(|end| part.ends_with(end))
        });
    if secret {
        NameSays::Secret
    } else if parts.iter().any(|part| HINT_PARTS.contains(part)) {
        NameSays::Maybe
    } else {
        NameSays::Nothing
    }
}

/// A file path such as `./keys/private.pem`.
fn is_path(value: &str) -> bool {
    let rooted = ["/", "./", "../", "~/"]
        .iter()
        .any(|start| value.starts_with(start));
    let extension = value
        .rsplit_once('.')
        .is_some_and(|(_, extension)| matches!(extension.len(), 1..=5));
    let nested = value.matches('/').count() >= 2;
    rooted && (extension || nested) && !tokens(value).any(is_generated)
}

/// Plain words and small numbers, such as `userId` or `uploads/images`.
fn is_wordy(value: &str) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .all(|part| {
            part.len() <= 4
                || (part.len() <= 20 && part.bytes().all(|byte| byte.is_ascii_alphabetic()))
        })
}

/// Named fields inside a value: the strings of a JSON document, or `key=value` pairs as in
/// `host=db;password=...` and URL queries.
fn fields(value: &str) -> impl Iterator<Item = (String, String)> {
    let mut fields = Vec::new();
    if value.starts_with(['{', '[']) {
        if let Ok(json) = serde_json::from_str::<Value>(value) {
            json_fields("", &json, &mut fields);
        }
    } else {
        for pair in value.split(['&', ';', ',', ' ', '\t', '\n', '\r']) {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            // `abc==` is base64, not a field.
            if !key.is_empty() && !value.trim_matches('=').is_empty() {
                fields.push((key.to_owned(), value.trim_matches(['"', '\'']).to_owned()));
            }
        }
    }
    fields.into_iter()
}

fn json_fields(key: &str, json: &Value, fields: &mut Vec<(String, String)>) {
    match json {
        Value::String(text) => fields.push((key.to_owned(), text.clone())),
        Value::Array(items) => {
            for item in items {
                json_fields(key, item, fields);
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                json_fields(key, value, fields);
            }
        }
        _ => {}
    }
}

/// The text behind a base64 value, when it is readable text.
fn decode_base64(value: &str) -> Option<String> {
    let bytes = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(value).ok())?;
    let text = String::from_utf8(bytes).ok()?;
    let readable = text
        .chars()
        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
    (readable && text.trim().len() >= MIN_SECRET_LEN).then_some(text)
}

/// The parts of a URL that can hold secrets.
#[derive(Clone, Copy)]
pub(super) struct Url<'a> {
    pub(super) user: Option<&'a str>,
    pub(super) password: Option<&'a str>,
    /// Everything after the host.
    rest: &'a str,
}

impl<'a> Url<'a> {
    pub(super) fn parse(value: &'a str) -> Option<Self> {
        let (scheme, rest) = value.split_once("://")?;
        let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && !value.contains(char::is_whitespace);
        if !valid {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let web = matches!(
            scheme.to_ascii_lowercase().as_str(),
            "http" | "https" | "ws" | "wss"
        );
        // Database passwords are often pasted without encoding, so they can hold `/`, `#` or `@`.
        let at = if web {
            rest[..end].rfind('@')
        } else {
            rest.rfind('@')
        };
        let Some(at) = at else {
            return Some(Self {
                user: None,
                password: None,
                rest: &rest[end..],
            });
        };
        let (user, password) = match rest[..at].split_once(':') {
            Some((user, password)) => (user, Some(password)),
            None => (&rest[..at], None),
        };
        let after = &rest[at + 1..];
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        Some(Self {
            user: Some(user),
            password,
            rest: &after[end..],
        })
    }

    /// The password when it is a real one, not `postgres` or nothing.
    fn real_password(&self) -> Option<&'a str> {
        self.password
            .filter(|password| !password.is_empty() && !is_common(&percent_decode(password)))
    }

    pub(super) fn holds_secret(&self, name: &str) -> bool {
        self.real_password().is_some()
            || !self.secrets().is_empty()
            // `https://hooks.example.com/<uuid>`: knowing the address is enough to use it.
            || (name.to_ascii_uppercase().contains("WEBHOOK")
                && self.rest.split('/').any(is_uuid))
    }

    fn secrets(&self) -> Vec<String> {
        let mut found = Vec::new();
        if let Some(password) = self.real_password() {
            for text in [password.to_owned(), percent_decode(password)] {
                if text.len() >= MIN_SECRET_LEN && !found.contains(&text) {
                    found.push(text);
                }
            }
        }
        if let Some(user) = self.user.filter(|user| tokens(user).any(is_generated)) {
            found.push(user.to_owned());
        }
        let (path, query) = self.rest.split_once('?').unwrap_or((self.rest, ""));
        for (key, value) in fields(query) {
            if is_sensitive(&key, &value) {
                found.push(percent_decode(&value));
                found.push(value);
            }
        }
        let generated = path
            .split('/')
            .filter(|part| tokens(part).any(is_generated));
        found.extend(generated.map(str::to_owned));
        found
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        if let Some(byte) = code {
            decoded.push(byte);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn leaves_configuration_alone() {
        for (name, value) in [
            ("NODE_ENV", "development"),
            ("AWS_REGION", "us-east-1"),
            ("APP_URL", "http://localhost:3000"),
            ("API_BASE", "https://api.example.com/v1/projects"),
            (
                "DATABASE_URL",
                "postgres://postgres:postgres@localhost:5432/app",
            ),
            ("REDIS_URL", "redis://localhost:6379"),
            ("POSTGRES_PASSWORD", "postgres"),
            ("ADMIN_PASSWORD", "changeme"),
            ("MODEL", "gpt-4o-mini-2024-07-18"),
            ("TOKEN_TTL", "3600000"),
            ("AUTH_TOKEN_URL", "https://auth.example.com/oauth/token"),
            ("SECRET_NAME", "my-app-secret"),
            ("PRIVATE_KEY_PATH", "./keys/private.pem"),
            ("SSL_PRIVATE_KEY", "/etc/ssl/private/server.key"),
            ("CACHE_KEY", "userId"),
            ("NEXT_PUBLIC_POSTHOG_KEY", "phc_a1b2c3d4e5f6g7h8i9j0k1l2"),
            ("TENANT_ID", "550e8400-e29b-41d4-a716-446655440000"),
            ("PWD", "/home/someone/project"),
            ("NODE_OPTIONS", "--max-old-space-size=8192"),
            ("LOG_FORMAT", "%h %l %u"),
            ("ADMIN_EMAIL", "admin@example.com"),
            ("API_TOKEN", "short"),
        ] {
            assert!(!is_sensitive(name, value), "{name}={value}");
            assert_eq!(secrets_in(name, value), strings(&[]), "{name}={value}");
        }
        let publishable = ["pk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        assert!(!is_sensitive("STRIPE_PUBLISHABLE_KEY", &publishable));
    }

    #[test]
    fn hides_secrets_by_name_or_value() {
        for (name, value) in [
            ("API_TOKEN", "development-token-value"),
            ("SMTP_PASS", "hunter2"),
            ("dbPassword", "correct horse battery staple"),
            ("PGPASSWORD", "Tr0ub4dor&3"),
            ("APP_KEY", "abc123xyz789"),
            ("PIN", "482910"),
            (
                "SENTRY_DSN",
                "https://0f8e7d6c5b4a39281706f5e4d3c2b1a0@o1.ingest.example.com/42",
            ),
            ("SOMETHING", "a1B2c3D4e5F6g7H8i9J0"),
            (
                "DATABASE_URL",
                "postgres://app:hunter2hunter2@db.example.com/app",
            ),
            (
                "WEBHOOK_URL",
                "https://hooks.example.com/550e8400-e29b-41d4-a716-446655440000",
            ),
            ("CONNECTION", "Server=db;User=app;Password=hunter2hunter2"),
        ] {
            assert!(is_sensitive(name, value), "{name}={value}");
            assert_eq!(secrets_in(name, value)[0], value, "{name}");
        }
    }

    #[test]
    fn finds_every_line_of_a_key() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let line = "a1B2".repeat(16);
        let key = format!("{begin}\n{line}\n# {line}c\n  dGFpbA==\n{end}");
        let one_line = key.replace('\n', "\\n");
        for (name, key) in [("TLS_KEY", &key), ("VALUE", &key), ("VALUE", &one_line)] {
            let found = secrets_in(name, key);
            assert_eq!(found[0], *key);
            for expected in [line.as_str(), &format!("{line}c"), "dGFpbA=="] {
                assert!(found.iter().any(|it| it == expected), "{expected}");
            }
            assert!(!found.contains(&end));
        }
    }

    #[test]
    fn finds_secrets_inside_values() {
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "DATABASE_URL",
                "postgres://app:p%40ss-w0rd@db.example.com/app",
                &["p%40ss-w0rd", "p@ss-w0rd"],
            ),
            // Not valid, but pasted all the time.
            (
                "DATABASE_URL",
                "postgres://app:p/ss@w0rd@db/app",
                &["p/ss@w0rd"],
            ),
            (
                "CONNECTION",
                "Server=db;User=app;Password=hunter2hunter2",
                &["hunter2hunter2"],
            ),
            (
                "API_URL",
                "https://api.example.com/v1?api_key=hunter2hunter2&page=1",
                &["hunter2hunter2"],
            ),
            (
                "ENCRYPTION_SECRETS",
                "first-secret,second-secret",
                &["first-secret", "second-secret"],
            ),
            (
                "SERVICE_ACCOUNT",
                r#"{"project":"my-app","private_key":"line one\nline two"}"#,
                &["line one\nline two"],
            ),
            // app:hunter2hunter2
            (
                "BASIC_AUTH_SECRET",
                "YXBwOmh1bnRlcjJodW50ZXIy",
                &["hunter2hunter2", "app:hunter2hunter2"],
            ),
        ];
        for (name, value, inside) in cases {
            let found = secrets_in(name, value);
            for secret in *inside {
                let known = found.iter().any(|text| text == secret);
                assert!(known, "{secret} is not in {found:?}");
            }
        }
    }
}
