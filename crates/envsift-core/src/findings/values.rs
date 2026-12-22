//! What values say about themselves: which ones are secrets, and what is wrong with them.

use super::{DEPLOYED_ENVIRONMENTS, Finding, FindingKind};
use crate::automatic;
use crate::envfiles::EnvFile;
use crate::parser::Entry;
use crate::quote::quote_name;
use crate::rules::{Severity, rules};
use crate::shape::{KeyMode, ShapeKind, shape};
use crate::time::iso_from_unix;

/// Days before an expiry that a JWT or certificate gets a finding.
pub const EXPIRY_WARNING_DAYS: i64 = 30;

/// Parts of values that people have to replace.
const PLACEHOLDER_WORDS: &[&str] = &[
    "change",
    "dummy",
    "example",
    "insert",
    "placeholder",
    "replace",
    "xxx",
    "your",
];

/// How a container reaches the machine it runs on.
const DOCKER_HOST: &str = "host.docker.internal";

/// Whether a value must stay secret: a provider rule says so, a generic secret shape matched
/// (private key, JWT, URL with a password), or the name says so.
pub fn is_secret_like(name: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let rules = rules();
    match rules.provider_rule(name, value) {
        Some(rule) => rule.is_secret(),
        None => rules.is_secret_value(name, value) || rules.is_secret_name(name),
    }
}

/// Whether a value must not reach the browser. Keys meant for browsers (publishable keys,
/// Firebase web keys) are fine.
pub fn is_public_secret(name: &str, value: &str) -> bool {
    let rules = rules();
    match rules.provider_rule(name, value) {
        Some(rule) => rule.severity <= Severity::High,
        None => rules.is_secret_value(name, value) || rules.is_secret_name(name),
    }
}

/// Whether the system, a platform or a tool sets the variable, so that it does not belong in
/// `.env.example`. See [`automatic::set_by`].
pub fn is_builtin(name: &str) -> bool {
    automatic::set_by(name).is_some()
}

/// Whether projects keep a file like this in git on purpose, for values that everybody shares: a
/// template, `.env.development`, `.env.test` or `urls.defaults`. Passwords of a local database
/// are normal in it. `.env.development.local` and `.dev.vars` are for one machine.
pub fn is_shared_by_design(file: &EnvFile) -> bool {
    let name = file.file_name();
    let is_private = name.strip_suffix(".local").is_some() || name.starts_with(".dev.vars");
    let is_shared = matches!(file.environment.as_str(), "development" | "test" | "ci")
        || name.contains("default");
    file.is_example() || (is_shared && !is_private)
}

/// Where the secrets of a shared file belong, for a sentence: next to `.env.development` that is
/// `.env.development.local`.
pub fn place_for_secrets(file: &EnvFile) -> String {
    let name = file.file_name();
    let place = "a file that git ignores";
    // Nothing loads `.env.defaults.local`.
    if file.is_example() || !name.starts_with(".env.") || name.contains("default") {
        return place.to_owned();
    }
    format!("{place}, such as {}.local", file.path)
}

/// What somebody could do with a value from git.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Leak {
    /// Use a service or a server: a provider's key, a private key, a database address.
    Key,
    /// Use the test mode of a provider.
    TestKey,
    /// Nothing without knowing where it is used: a password, a signing secret.
    Password,
}

/// The secrets in one env file that would matter to other people.
pub(super) struct Secrets<'a> {
    /// Their variables, in file order.
    pub(super) names: Vec<&'a str>,
    /// Whether one of them is a [`Leak::Key`].
    pub(super) has_key: bool,
}

impl<'a> Secrets<'a> {
    pub(super) fn of(file: &'a EnvFile) -> Self {
        let is_template = file.is_example();
        let is_shared = is_shared_by_design(file);
        let mut secrets = Self {
            names: Vec::new(),
            has_key: false,
        };
        for entry in file.document.unique_entries() {
            let leak = leak(&entry.key, &entry.value).filter(|leak| match leak {
                // The address of a database is an example in a template, whatever it looks like.
                Leak::Key => !is_template || !entry.value.contains("://"),
                Leak::TestKey => !is_template,
                Leak::Password => !is_shared,
            });
            if let Some(leak) = leak {
                secrets.names.push(&entry.key);
                secrets.has_key |= leak == Leak::Key;
            }
        }
        secrets
    }
}

fn leak(name: &str, value: &str) -> Option<Leak> {
    let rules = rules();
    let lower = value.to_ascii_lowercase();
    let is_placeholder = value.starts_with(['$', '<', '{'])
        || rules.is_weak_value(value)
        || PLACEHOLDER_WORDS.iter().any(|word| lower.contains(word));
    if value.is_empty() || is_placeholder {
        return None;
    }
    if let Some(rule) = rules.provider_rule(name, value) {
        return match rule.mode {
            _ if !rule.is_secret() => None,
            Some(KeyMode::Test) => Some(Leak::TestKey),
            _ => Some(Leak::Key),
        };
    }
    let shape = shape(name, value);
    match shape.kind {
        ShapeKind::PemPrivateKey => Some(Leak::Key),
        ShapeKind::Jwt | ShapeKind::Secret => Some(Leak::Password),
        _ if rules.is_secret_value(name, value) => {
            // Everybody knows the password of a database on this machine or next to the app in
            // Compose, where the host is only a word.
            let is_far = |host: &str| host.contains('.') && !host.starts_with("127.");
            let host = shape.host.as_deref().unwrap_or_default();
            (is_far(host) && host != DOCKER_HOST).then_some(Leak::Key)
        }
        _ => None,
    }
}

/// What is wrong with one value: a placeholder, a live key in development, an expired token or a
/// secret that reaches the browser.
pub(super) fn value_findings(file: &EnvFile, entry: &Entry, now: i64, findings: &mut Vec<Finding>) {
    let name = entry.key.as_str();
    let value = entry.value.as_str();
    let path = file.path.as_str();
    let environment = file.environment.as_str();
    if value.is_empty() {
        return;
    }
    let rules = rules();
    let located = |finding: Finding| finding.variable(name).file(path).line(entry.line);
    if rules.is_weak_value(value) && rules.is_secret_name(name) {
        let title = format!("{name} in {path} is a placeholder");
        let detail = "Well-known values like this are the first thing attackers try.";
        let is_deployed = DEPLOYED_ENVIRONMENTS.contains(&environment);
        let severity = if is_deployed {
            Severity::High
        } else {
            Severity::Low
        };
        let finding = Finding::new(FindingKind::WeakValue, severity, title, detail.into());
        let mut finding = located(finding).fix("Generate a random value.");
        finding.command = if is_deployed {
            Some("openssl rand -base64 32".to_owned())
        } else {
            quote_name(name).map(|name| format!("envsift setup --only {name}"))
        };
        findings.push(finding);
    }
    let shape = shape(name, value);
    let severity = match environment {
        "development" | "local" | "test" => Some(Severity::High),
        // Development loads the plain file too, but on a server it may hold what belongs there.
        "default" => Some(Severity::Medium),
        _ => None,
    };
    if let Some(severity) = severity.filter(|_| shape.mode == Some(KeyMode::Live)) {
        let provider = shape.provider.as_deref().unwrap_or("provider");
        let title = format!("Live {provider} key in {path}: {name}");
        let detail = format!(
            "{name} holds a live key, and development loads this file. A mistake there touches \
             real data."
        );
        let finding = Finding::new(FindingKind::LiveKeyInDev, severity, title, detail);
        let fix = "Use a test key here and keep live keys in production secrets.";
        findings.push(located(finding).fix(fix));
    }
    let expires_at = shape.expires_at.as_deref().unwrap_or_default();
    if let Some(severity) = expiry_severity(expires_at, now) {
        let state = if severity == Severity::High {
            "has expired"
        } else {
            "expires soon"
        };
        let title = format!("{name} in {path} {state}");
        let detail = format!("It expires at {expires_at}.");
        let finding = Finding::new(FindingKind::Expiring, severity, title, detail);
        findings.push(located(finding).fix("Issue a new one and replace it."));
    }
    let prefix = rules.public_prefix(name);
    if let Some(prefix) = prefix.filter(|_| is_public_secret(name, value)) {
        let prefix = &prefix.prefix;
        let title = format!("{name} is a secret with a public prefix");
        let is_certain = leak(name, value) == Some(Leak::Key);
        let (severity, why) = if is_certain {
            (Severity::Critical, "")
        } else {
            (Severity::High, " Its name says that it is a secret.")
        };
        let detail = format!(
            "{prefix} variables are bundled into client code, so anyone can read this value \
             in the browser.{why}"
        );
        let finding = Finding::new(FindingKind::PublicSecret, severity, title, detail);
        let fix = format!("Drop {prefix}, use it on the server only, then rotate it.");
        findings.push(located(finding).fix(fix));
    }
}

/// `High` when `expires_at` (ISO 8601) is past, `Medium` when it is within
/// [`EXPIRY_WARNING_DAYS`].
fn expiry_severity(expires_at: &str, now: i64) -> Option<Severity> {
    if expires_at.is_empty() {
        None
    } else if expires_at <= iso_from_unix(now).as_str() {
        Some(Severity::High)
    } else if expires_at <= iso_from_unix(now + EXPIRY_WARNING_DAYS * 86_400).as_str() {
        Some(Severity::Medium)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;
    use crate::envfiles::environment_of;
    use crate::parser::parse;

    const NOW: i64 = 1_700_000_000;

    fn env_file(path: &str, text: &str) -> EnvFile {
        EnvFile {
            path: path.to_owned(),
            environment: environment_of(path),
            link_to: None,
            document: parse(text),
            gitignored: true,
            tracked: false,
        }
    }

    fn findings(path: &str, text: &str) -> Vec<(FindingKind, Severity)> {
        let file = env_file(path, text);
        let mut findings = Vec::new();
        for entry in file.document.unique_entries() {
            value_findings(&file, entry, NOW, &mut findings);
        }
        let findings = findings.into_iter();
        findings.map(|it| (it.kind, it.severity)).collect()
    }

    fn live_key() -> String {
        format!("sk_{}_{}", "live", "ab12".repeat(6))
    }

    #[test]
    fn a_live_key_is_a_problem_where_development_reads_it() {
        let text = format!("STRIPE_SECRET_KEY={}\n", live_key());
        let live = FindingKind::LiveKeyInDev;
        assert_eq!(findings(".env.local", &text), [(live, Severity::High)]);
        assert_eq!(findings(".env", &text), [(live, Severity::Medium)]);
        assert_eq!(findings(".env.production", &text).len(), 0);

        let file = env_file(".env", &text);
        let mut found = Vec::new();
        for entry in file.document.unique_entries() {
            value_findings(&file, entry, NOW, &mut found);
        }
        let title = "Live Stripe key in .env: STRIPE_SECRET_KEY";
        assert_eq!(found[0].title, title);
    }

    #[test]
    fn a_placeholder_is_worse_where_people_are() {
        let text = "SESSION_SECRET=changeme\n";
        let weak = FindingKind::WeakValue;
        assert_eq!(findings(".env", text), [(weak, Severity::Low)]);
        assert_eq!(findings(".env.production", text), [(weak, Severity::High)]);
    }

    #[test]
    fn secrets_with_a_public_prefix_reach_the_browser() {
        let public = FindingKind::PublicSecret;
        let key = format!("NEXT_PUBLIC_STRIPE_KEY={}\n", live_key());
        let found = findings(".env.production", &key);
        assert_eq!(found, [(public, Severity::Critical)]);
        // Only the name says that it is one.
        let found = findings(".env", "NEXT_PUBLIC_TOKEN=abcabcabcabc\n");
        assert_eq!(found, [(public, Severity::High)]);
        let publishable = "x".repeat(24);
        let publishable = format!("NEXT_PUBLIC_STRIPE_KEY=pk_live_{publishable}\n");
        assert_eq!(findings(".env.production", &publishable).len(), 0);
    }

    #[test]
    fn finds_expiring_tokens() {
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let token = |exp: i64| {
            let header = engine.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
            let payload = engine.encode(format!("{{\"exp\":{exp}}}"));
            format!("{header}.{payload}.sig")
        };
        let text = format!(
            "OLD_TOKEN={}\nSOON_TOKEN={}\nLATER_TOKEN={}\n",
            token(NOW - 10),
            token(NOW + 86_400),
            token(NOW + 365 * 86_400)
        );
        let expiring = FindingKind::Expiring;
        let expected = [(expiring, Severity::High), (expiring, Severity::Medium)];
        assert_eq!(findings(".env.production", &text), expected);
    }

    #[test]
    fn knows_what_a_value_from_git_is_good_for() {
        let password = "ab12".repeat(8);
        let url = |host: &str| format!("postgres://app:{password}@{host}:5432/app");
        let test_key = format!("sk_{}_{}", "test", "ab12".repeat(6));
        for (name, value, expected) in [
            ("STRIPE_SECRET_KEY", live_key(), Some(Leak::Key)),
            ("DATABASE_URL", url("db.acme.dev"), Some(Leak::Key)),
            ("STRIPE_SECRET_KEY", test_key, Some(Leak::TestKey)),
            ("SESSION_SECRET", password.clone(), Some(Leak::Password)),
            ("DATABASE_URL", url("localhost"), None),
            ("DATABASE_URL", url("127.0.0.1"), None),
            ("DATABASE_URL", url("postgres"), None),
            ("SESSION_SECRET", "your-session-secret".to_owned(), None),
            ("SESSION_SECRET", "changeme".to_owned(), None),
            ("SESSION_SECRET", String::new(), None),
            ("PORT", "3000".to_owned(), None),
        ] {
            assert_eq!(leak(name, &value), expected, "{name}");
        }
    }

    #[test]
    fn passwords_are_normal_in_files_that_projects_share() {
        let text = format!("DB_PASSWORD={}\nPORT=1\n", "ab12".repeat(4));
        assert_eq!(Secrets::of(&env_file(".env", &text)).names, ["DB_PASSWORD"]);
        for path in [".env.development", ".env.test", "docker/urls.defaults"] {
            let file = env_file(path, &text);
            assert_eq!(Secrets::of(&file).names.len(), 0, "{path}");
        }
        // These are for one machine.
        for path in [".env.development.local", ".env.test.local", ".dev.vars"] {
            let file = env_file(path, &text);
            assert_eq!(Secrets::of(&file).names, ["DB_PASSWORD"], "{path}");
        }
        for mode in ["live", "test"] {
            let key = format!("sk_{mode}_{}", "ab12".repeat(6));
            let text = format!("STRIPE_SECRET_KEY={key}\n");
            let file = env_file(".env.development", &text);
            let secrets = Secrets::of(&file);
            assert_eq!(secrets.names, ["STRIPE_SECRET_KEY"], "{mode}");
            assert_eq!(secrets.has_key, mode == "live");
        }
    }
}
