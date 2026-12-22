//! Secret detection in config files, shell history, AI tool files and staged files, on top of
//! the shared secret rules.
//!
//! Lines are checked three ways: provider rules on the value of each assignment (`KEY=value`,
//! `key: "value"`, `key := value`), provider rules on the whole line, and the values that are
//! secrets because of where they are (a secret-looking name, a bearer token, a URL login).
//! Values are only kept in memory long enough to fingerprint and mask them.

use std::path::PathBuf;
use std::sync::LazyLock;

use envsift_core::rules::{SecretRule, Severity, rules};
use envsift_core::shape::{KeyMode, shape};
use envsift_core::time::{iso_from_unix, now_unix};
use envsift_crypto::encoding::b64url_decode;
use regex::Regex;

/// A line containing this marker is never reported.
pub const ALLOW_MARKER: &str = "envsift:allow";

/// Id of the Google service account rule. It matches the `type` line of a key file, which is a
/// secret only with the private key that follows.
pub const SERVICE_ACCOUNT_RULE: &str = "google-service-account";

/// How many lines of a key file may come before its private key.
const LINES_TO_KEY: usize = 10;

/// Id of the PEM private key rule. Its match is only the `BEGIN` line, so the whole block is
/// used as the value.
pub const PRIVATE_KEY_RULE: &str = "private-key";

/// Id of the rule for any JSON web token.
pub const JWT_RULE: &str = "jwt";

/// Id of the rule for a database URL with a password.
pub const DATABASE_RULE: &str = "database-url";

/// Id of the Google API key rule. Some of these keys are public by design.
pub const GOOGLE_KEY_RULE: &str = "google-api-key";

/// Values shorter than this are never reported as generic credentials.
const MIN_CREDENTIAL_LEN: usize = 8;

/// Shortest value that can be told apart from a word by its randomness.
const MIN_RANDOM_LEN: usize = 16;

/// Longest PEM block read after a `BEGIN` line.
const MAX_PEM_LINES: usize = 200;

/// Shortest run of base64 that is key material.
const MIN_KEY_LINE: usize = 40;

/// Letters in order, which no generated key holds.
const ALPHABET_RUN: &str = "abcdefgh";

/// One character this often in a row is filler, not randomness.
const FILLER_RUN: usize = 8;

/// Findings kept per line: more would only repeat themselves, and make the check quadratic.
pub const MAX_PER_LINE: usize = 100;

/// Words that only a sample key is made of, as in `xoxb-test-token`.
const SAMPLE_WORDS: &[&str] = &[
    "demo", "dummy", "fake", "invalid", "mock", "secret", "token",
];

/// Ends of names that hold a position in a list, not a secret.
const PAGING_NAMES: &[&str] = &[
    "CONTINUATION_TOKEN",
    "NEXT_TOKEN",
    "PAGE_TOKEN",
    "PAGINATION_TOKEN",
    "SYNC_TOKEN",
];

/// Start of the account key that the Azure storage emulator publishes.
const AZURITE_KEY: &str = concat!("Eby8vdM02x", "NOcqFlqUwJP");

/// Passwords that compose files and documentation ship as defaults.
const DEFAULT_PASSWORDS: &[&str] = &[
    "devpass",
    "docker",
    "guest",
    "mariadb",
    "mongodb",
    "mysql",
    "pass",
    "postgres",
    "postgresql",
    "prisma",
    "rabbitmq",
    "redis",
    "root",
    "testpass",
    "user",
];

/// Parts of a value that show it stands for something else.
const PLACEHOLDERS: &[&str] = &[
    "${",
    "{{",
    "...",
    "…",
    "xxxx",
    "****",
    "••••",
    "your_",
    "your-",
    "<your",
    "example",
    "placeholder",
    "changeme",
    "change_me",
    "change-me",
    "replace_",
    "replace-",
    "dummy",
    "redacted",
    "sample",
];

/// Last words of names that describe a secret without holding it: `TOKEN_URL`, `SECRET_NAME`.
const DESCRIBING: &[&str] = &[
    "ADDRESS",
    "AGE",
    "AT",
    "DIR",
    "DOMAIN",
    "ENABLED",
    "ENDPOINT",
    "ENV",
    "EXPIRED",
    "EXPIRES",
    "EXPIRY",
    "FIELD",
    "FILE",
    "HEADER",
    "HINT",
    "HOST",
    "ID",
    "IDS",
    "IN",
    "LABEL",
    "LEN",
    "LENGTH",
    "MAX",
    "MIN",
    "NAME",
    "PARAM",
    "PATH",
    "PATTERN",
    "PLACEHOLDER",
    "PREFIX",
    "REGEX",
    "REQUIRED",
    "SCOPE",
    "SCOPES",
    "SUFFIX",
    "TTL",
    "TYPE",
    "URI",
    "URL",
    "VAR",
    "VERSION",
];

/// `name = value`, with the name and the value quoted or not.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    built_in(concat!(
        // PowerShell writes `$env:NAME = "value"`.
        r#"(?:^|[^A-Za-z0-9_.])(?:\$env:)?["']?(?P<name>[A-Za-z_][A-Za-z0-9_.-]+)["']?"#,
        r"(?:\s*:\s*(?:str|string|String|bytes|Optional\[str\]))?",
        r"\s*(?::=|=>|===|==|!=|=|:)\s*",
        r#"(?:"(?P<double>(?:[^"\\]|\\.)+)"|'(?P<single>(?:[^'\\]|\\.)+)'|`(?P<tick>[^`]+)`"#,
        r#"|(?P<bare>[^\s"'`,;(){}\[\]<>|&]+))"#,
    ))
});

static BEARER: LazyLock<Regex> =
    LazyLock::new(|| built_in(r"(?i)\bbearer[ \t]+([A-Za-z0-9._~+/=-]{16,})"));

static LOGIN_URL: LazyLock<Regex> =
    LazyLock::new(|| built_in(r#"[A-Za-z][A-Za-z0-9+.-]*://[^\s"'<>`/]+@[^\s"'<>`]+"#));

fn built_in(pattern: &str) -> Regex {
    match Regex::new(pattern) {
        Ok(regex) => regex,
        Err(error) => unreachable!("built-in pattern: {error}"),
    }
}

/// What kind of secret was found. Never holds the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// Secret rule id, when a rule matched.
    pub rule_id: Option<String>,
    /// Human readable name, for example `Stripe live secret key`.
    pub label: String,
    /// Who issued the secret.
    pub provider: Option<String>,
    /// How bad a leak is.
    pub severity: Severity,
    /// A live production credential: `guard` blocks commits that contain one.
    pub live: bool,
    /// A test mode key.
    pub test: bool,
    /// Where to revoke or rotate it.
    pub revoke_url: Option<String>,
}

impl Detection {
    /// The detection for a rule match.
    pub fn from_rule(rule: &SecretRule) -> Self {
        let severe = matches!(rule.severity, Severity::Critical | Severity::High);
        let live = match rule.mode {
            Some(KeyMode::Live) => true,
            Some(KeyMode::Test) => false,
            None => (severe && !rule.generic) || rule.id == PRIVATE_KEY_RULE,
        };
        Self {
            rule_id: Some(rule.id.clone()),
            label: rule.label.clone(),
            provider: Some(rule.provider.clone()),
            severity: rule.severity,
            live: live && rule.is_secret(),
            test: rule.mode == Some(KeyMode::Test),
            revoke_url: rule.revoke_url.clone(),
        }
    }

    /// A password or token found by its name only.
    pub fn credential(label: impl Into<String>) -> Self {
        Self {
            rule_id: None,
            label: label.into(),
            provider: None,
            severity: Severity::High,
            live: false,
            test: false,
            revoke_url: None,
        }
    }

    /// Whether this is a private key (displayed without any of its characters).
    pub fn is_private_key(&self) -> bool {
        matches!(
            self.rule_id.as_deref(),
            Some(PRIVATE_KEY_RULE | SERVICE_ACCOUNT_RULE)
        )
    }
}

/// A variable of an env file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvUse {
    /// Variable name.
    pub name: String,
    /// The env file.
    pub file: PathBuf,
    /// Its name or a provider rule says the value is a secret; otherwise it is only generated
    /// looking.
    pub secret: bool,
}

/// A secret found in text.
#[derive(Debug, Clone)]
pub struct Found {
    /// What was found.
    pub detection: Detection,
    /// The secret itself. Fingerprint or mask it; never print it.
    pub value: String,
    /// The variable or key it was assigned to, when there was one.
    pub variable: Option<String>,
    /// 1-based line number.
    pub line: usize,
    /// The env file variable this is a copy of.
    pub env: Option<EnvUse>,
}

/// Which values count because of their name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Names {
    /// Settings, shell commands and logs: quoted or not.
    Settings,
    /// Program source, where an unquoted word is a variable: quoted values only.
    Source,
}

/// Finds secrets line by line.
pub fn scan_text(text: &str, names: Names) -> Vec<Found> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !line.contains(ALLOW_MARKER) {
            scan_line(line, index + 1, names, &mut found);
        }
    }
    fill_pem_blocks(&lines, &mut found);
    found
}

/// Classifies the value of a variable (for parsed `.env` entries).
pub fn classify_entry(name: &str, value: &str) -> Option<Detection> {
    rules()
        .find_named(name, value)
        .into_iter()
        .find(|found| is_real(found.rule, &value[found.start..found.end]))
        .map(|found| Detection::from_rule(found.rule))
}

/// Whether a rule match is a secret, not a sample of one.
pub fn is_real(rule: &SecretRule, matched: &str) -> bool {
    // A URL is a sample when its password is: a host or a path can hold any word.
    let sample = if matched.contains("://") {
        is_placeholder(url_login(matched).map_or(matched, |login| login.password))
    } else {
        is_sample(matched)
    };
    rule.is_secret() && (rule.id == PRIVATE_KEY_RULE || !sample)
}

/// Whether a value in a provider's format is one that documentation and tests write:
/// placeholders, typed-in filler and words like `xoxb-test-token` with no random part.
pub fn is_sample(value: &str) -> bool {
    let words = || value.split(['-', '_']);
    let sample_word = |word: &str| {
        SAMPLE_WORDS
            .iter()
            .any(|sample| word.eq_ignore_ascii_case(sample))
    };
    is_placeholder(value)
        || is_filler(value)
        || (words().all(|word| word.len() < MIN_RANDOM_LEN) && words().any(sample_word))
}

/// `sk-abcdefgh...` and `whsec_00000000...`: typed, not generated.
fn is_filler(value: &str) -> bool {
    let mut last = 0;
    let mut run = 0;
    value.to_ascii_lowercase().contains(ALPHABET_RUN)
        || value.bytes().any(|byte| {
            run = if byte == last { run + 1 } else { 1 };
            last = byte;
            run >= FILLER_RUN && byte.is_ascii_alphanumeric()
        })
}

/// Whether a value holds a long run of mixed letters and digits, as generated keys do and made
/// up values, model names and image tags do not.
pub fn has_random_run(value: &str) -> bool {
    let mut runs = value.split(|character: char| !character.is_ascii_alphanumeric());
    runs.any(|run| {
        run.len() >= MIN_RANDOM_LEN
            && run.bytes().any(|byte| byte.is_ascii_digit())
            && run.bytes().any(|byte| byte.is_ascii_alphabetic())
    })
}

/// Classifies a lone value: a provider rule, else a generic credential with `label` when the
/// value looks like one.
pub fn classify_value(value: &str, label: &str) -> Option<Detection> {
    by_rule(value).or_else(|| plausible_credential(value).then(|| Detection::credential(label)))
}

/// Classifies what a credential store holds: a provider rule, else any value that is not a
/// placeholder. Short and weak passwords count, they are stored to be used.
pub fn classify_stored(value: &str, label: &str) -> Option<Detection> {
    by_rule(value).or_else(|| {
        let real = !value.is_empty() && !is_placeholder(value);
        real.then(|| Detection::credential(label))
    })
}

fn by_rule(value: &str) -> Option<Detection> {
    rules()
        .find(value)
        .into_iter()
        .find(|found| found.rule.is_secret())
        .map(|found| Detection::from_rule(found.rule))
}

/// The secret in a URL's user info (`https://user:token@host/...`).
///
/// A password is reported when a rule matches or it looks like a credential. A user name alone
/// (`https://ghp_...@github.com`) is reported only when a provider rule matches it.
pub fn url_secret(url: &str) -> Option<(Detection, String)> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (user_info, host) = authority.rsplit_once('@')?;
    let label = format!("Credential in a URL for {host}");
    match user_info.split_once(':') {
        Some((_, password)) if !password.is_empty() => {
            let detection = classify_value(password, &label)?;
            Some((detection, password.to_owned()))
        }
        _ => {
            let user = user_info.split(':').next().unwrap_or(user_info);
            Some((by_rule(user)?, user.to_owned()))
        }
    }
}

/// The login in a URL, for example of a database URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrlLogin<'a> {
    /// User name, maybe empty.
    pub user: &'a str,
    /// Password, maybe empty.
    pub password: &'a str,
    /// Host without port or brackets.
    pub host: &'a str,
}

/// The login of a URL written as `scheme://user:password@host`.
pub fn url_login(url: &str) -> Option<UrlLogin<'_>> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (user_info, address) = authority.rsplit_once('@')?;
    let (user, password) = user_info.split_once(':')?;
    let host = match address.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => address.split([':', ',']).next().unwrap_or_default(),
    };
    Some(UrlLogin {
        user,
        password,
        host,
    })
}

/// Whether a password is a default that everybody knows.
pub fn is_weak_password(user: &str, password: &str) -> bool {
    password.len() < 6
        || password == user
        || rules().is_weak_value(password)
        || is_placeholder(password)
        || DEFAULT_PASSWORDS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(password))
}

/// Whether a host is this machine, a compose service or reserved for documentation.
pub fn is_local_host(host: &str) -> bool {
    const RESERVED: &[&str] = &[
        ".local",
        ".localhost",
        ".test",
        ".example",
        ".invalid",
        "example.com",
        "example.org",
        "example.net",
    ];
    let host = host.to_ascii_lowercase();
    matches!(
        host.as_str(),
        "localhost" | "0.0.0.0" | "::1" | "host.docker.internal"
    ) || host.starts_with("127.")
        || !host.contains(['.', ':'])
        || RESERVED.iter().any(|suffix| host.ends_with(suffix))
        || is_placeholder(&host)
}

/// Whether a value was encrypted to be committed, as dotenvx and `envsift team` do.
pub fn is_encrypted(value: &str) -> bool {
    value.starts_with("enc:v1:") || value.starts_with("encrypted:")
}

/// Whether a JSON web token is still worth something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jwt {
    /// Not expired, or without an expiry.
    Usable,
    /// Past its `exp` claim.
    Expired,
    /// The sample token of jwt.io.
    Example,
}

/// What state a JSON web token is in.
pub fn jwt_state(token: &str) -> Jwt {
    let payload = token.split('.').nth(1);
    let payload = payload.and_then(|part| b64url_decode(part).ok());
    let sample = payload.is_some_and(|bytes| {
        let claims = String::from_utf8_lossy(&bytes);
        // jwt.io's token, and the keys of a local Supabase that everybody has.
        claims.contains("John Doe") || claims.contains("supabase-demo")
    });
    if sample {
        return Jwt::Example;
    }
    match shape("TOKEN", token).expires_at {
        Some(expires) if expires < iso_from_unix(now_unix()) => Jwt::Expired,
        _ => Jwt::Usable,
    }
}

/// Whether the text around a Google API key says it ships to browsers: a Firebase web config or
/// the Maps script tag.
pub fn mentions_public_google_key(text: &str) -> bool {
    [
        "authDomain",
        "firebaseapp.com",
        "firebaseConfig",
        "maps/api/js",
    ]
    .iter()
    .any(|mark| text.contains(mark))
}

/// Whether a value is not a leak: a fake made by `envsift-proxy`, or the published key of the
/// Azure storage emulator.
pub fn is_harmless(value: &str) -> bool {
    envsift_proxy::is_fake(value)
        || value.starts_with(AZURITE_KEY)
        || url_login(value).is_some_and(|login| envsift_proxy::is_fake(login.password))
}

/// Whether a value stands for something else: `${TOKEN}`, `<your-key>`, `sk-...`.
pub fn is_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.starts_with(['$', '<', '%', '{', '['])
        || PLACEHOLDERS.iter().any(|mark| lower.contains(mark))
}

/// Whether a value could be a real password or token rather than a placeholder or a path.
pub fn plausible_credential(value: &str) -> bool {
    let value = value.trim();
    let something_else = value.starts_with(['/', '~', '.'])
        || value.chars().any(char::is_whitespace)
        || matches!(value, "true" | "false" | "null" | "none");
    let first = value.chars().next();
    let repeated = value.chars().all(|character| Some(character) == first);
    value.chars().count() >= MIN_CREDENTIAL_LEN
        && !something_else
        && !repeated
        && !is_placeholder(value)
        && !rules().is_weak_value(value)
}

/// Whether a value is longer or more mixed than an ordinary word, as a password is.
pub fn is_distinctive(value: &str) -> bool {
    let length = value.chars().count();
    if length >= MIN_RANDOM_LEN {
        return true;
    }
    let has = |test: fn(&char) -> bool| value.chars().any(|character| test(&character));
    length >= MIN_CREDENTIAL_LEN
        && (has(char::is_ascii_digit)
            || (has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase))
            || value
                .chars()
                .any(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.' | ' ')))
}

/// Whether a value looks randomly generated, as keys and strong passwords do.
pub fn looks_random(value: &str) -> bool {
    let value = value.trim();
    // Generated keys are ASCII; a long word of another script is a word.
    if value.chars().count() < MIN_RANDOM_LEN
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
        || value.contains("://")
        || value.starts_with(['/', '.', '~'])
        || is_placeholder(value)
        || is_identifier(value)
    {
        return false;
    }
    let digit = value.bytes().any(|byte| byte.is_ascii_digit());
    let letter = value.bytes().any(|byte| byte.is_ascii_alphabetic());
    let hex = value
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
    digit && letter && entropy(value) >= if hex { 3.0 } else { 3.5 }
}

/// Ids that look random and are no secrets: UUIDs and blockchain addresses.
pub fn is_identifier(value: &str) -> bool {
    let hex = |part: &str| part.bytes().all(|byte| byte.is_ascii_hexdigit());
    let groups = || value.split('-');
    let uuid = groups().map(str::len).eq([8, 4, 4, 4, 12]) && groups().all(hex);
    let address = value.strip_prefix("0x");
    uuid || address.is_some_and(|rest| rest.len() == 40 && hex(rest))
}

/// Shannon entropy in bits per byte.
fn entropy(value: &str) -> f64 {
    let mut counts = [0_u32; 256];
    for byte in value.bytes() {
        counts[usize::from(byte)] += 1;
    }
    let total = f64::from(u32::try_from(value.len()).unwrap_or(u32::MAX));
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let share = f64::from(*count) / total;
            -share * share.log2()
        })
        .sum()
}

/// Whether a normalized name says its value is secret.
pub fn is_secret_variable(name: &str) -> bool {
    rules().is_secret_name(name) || name.split('_').any(|word| matches!(word, "PASS" | "PWD"))
}

/// Whether a normalized name describes a secret without holding it.
pub fn describes_secret(name: &str) -> bool {
    let last = name.rsplit('_').next();
    last.is_some_and(|word| DESCRIBING.contains(&word))
        || PAGING_NAMES.iter().any(|end| name.ends_with(end))
}

/// Whether a normalized name says its value is public.
pub fn is_public_name(name: &str) -> bool {
    rules().public_prefix(name).is_some()
        || name
            .split('_')
            .any(|word| matches!(word, "PUBLIC" | "PUBLISHABLE"))
}

/// One `name = value` on a line.
#[derive(Debug, Clone, Copy)]
struct Assignment<'a> {
    name: &'a str,
    value: &'a str,
    quoted: bool,
    /// What follows the value.
    rest: &'a str,
}

fn assignments(line: &str) -> impl Iterator<Item = Assignment<'_>> {
    ASSIGNMENT.captures_iter(line).filter_map(|captures| {
        let name = captures.name("name")?.as_str();
        let groups = ["double", "single", "tick"];
        let quoted = groups.iter().find_map(|group| captures.name(group));
        let value = quoted.or_else(|| captures.name("bare"))?;
        Some(Assignment {
            name,
            value: value.as_str(),
            quoted: quoted.is_some(),
            rest: &line[value.end()..],
        })
    })
}

/// `resolved-by-dify`, `encrypted_server_url`.
fn is_words(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || b"-_.".contains(&byte))
}

/// Whether an assignment holds a secret, judging by its name.
fn holds_secret(assignment: &Assignment<'_>) -> bool {
    let name = normalize_name(assignment.name);
    is_secret_variable(&name)
        && !describes_secret(&name)
        && !is_public_name(&name)
        && assignment.value.is_ascii()
        // A number, an option or the default of `${VAR:-default}`, or the rest of `Token::Name`.
        && assignment.value.parse::<f64>().is_err()
        && !assignment.value.starts_with(['-', ':'])
        && !is_encrypted(assignment.value)
        && plausible_credential(assignment.value)
        && is_distinctive(assignment.value)
        && !is_reference(assignment)
        && !is_public_value(assignment.value)
}

/// Whether a rule says the whole value is public, such as a Supabase anon key.
fn is_public_value(value: &str) -> bool {
    let found = rules().find(value);
    found
        .iter()
        .any(|hit| !hit.rule.is_secret() && hit.end - hit.start == value.len())
}

/// `API_KEY`, `"client_secret"`, `process.env.KEY`, `getKey(`: the name of a value, not one.
fn is_reference(assignment: &Assignment<'_>) -> bool {
    let value = assignment.value;
    let env_name = value.contains('_')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
    let words = normalize_name(value);
    let label = !value.bytes().any(|byte| byte.is_ascii_digit())
        && (is_dotted_path(value)
            || ["SECRET", "TOKEN", "PASSWORD", "CREDENTIAL", "KEY"]
                .iter()
                .any(|word| words.contains(word)));
    let code =
        !assignment.quoted && (assignment.rest.starts_with(['(', '[']) || is_dotted_path(value));
    env_name || label || code
}

fn is_dotted_path(value: &str) -> bool {
    let identifier = |part: &str| {
        !part.starts_with(|c: char| c.is_ascii_digit())
            && !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '?')
    };
    value.contains('.') && value.split('.').all(identifier)
}

/// Adds the secrets of one line to `found`.
pub(super) fn scan_line(line: &str, number: usize, names: Names, found: &mut Vec<Found>) {
    let rules = rules();
    let assigned: Vec<Assignment<'_>> = assignments(line).collect();
    for assignment in &assigned {
        let name = normalize_name(assignment.name);
        for hit in rules.find_named(&name, assignment.value) {
            let text = &assignment.value[hit.start..hit.end];
            if is_real(hit.rule, text) {
                let detection = Detection::from_rule(hit.rule);
                push(found, detection, text, Some(assignment.name), number);
            }
        }
    }
    for hit in rules.find(line) {
        let text = &line[hit.start..hit.end];
        if is_real(hit.rule, text) {
            let detection = Detection::from_rule(hit.rule);
            push(found, detection, text, None, number);
        }
    }
    // What no rule knows: by name, as a bearer token or as the login of a URL.
    for assignment in &assigned {
        // In source code a UUID is an id, and lowercase words are a name, not a credential.
        let literal = names == Names::Settings
            || (assignment.quoted
                && !is_identifier(assignment.value)
                && !is_words(assignment.value));
        if literal && holds_secret(assignment) {
            let detection = Detection::credential(format!("Credential ({})", assignment.name));
            let name = Some(assignment.name);
            push(found, detection, assignment.value, name, number);
        }
    }
    for captures in BEARER.captures_iter(line) {
        let token = captures.get(1).map(|token| token.as_str());
        let token = token.filter(|token| looks_random(token) && !is_public_value(token));
        if let Some(token) = token {
            let detection = Detection::credential("Bearer token");
            push(found, detection, token, None, number);
        }
    }
    for url in LOGIN_URL.find_iter(line) {
        if let Some((detection, secret)) = url_secret(url.as_str()) {
            if detection.rule_id.is_none() || !is_sample(&secret) {
                push(found, detection, &secret, None, number);
            }
        }
    }
}

/// Adds a finding unless the same value was already found on this line.
fn push(found: &mut Vec<Found>, detection: Detection, value: &str, key: Option<&str>, line: usize) {
    let mut on_line = 0;
    let duplicate = found
        .iter()
        .rev()
        .take_while(|item| item.line == line)
        .inspect(|_| on_line += 1)
        .any(|item| item.value.contains(value) || value.contains(item.value.as_str()));
    if duplicate || on_line >= MAX_PER_LINE || value.is_empty() {
        return;
    }
    found.push(Found {
        detection,
        value: value.to_owned(),
        variable: key.map(str::to_owned),
        line,
        env: None,
    });
}

/// A private key match is only its `BEGIN` line: the value is the whole block. Code and
/// templates often hold the line, or the `type` of a key file, without a key: those are dropped.
pub(super) fn fill_pem_blocks(lines: &[&str], found: &mut Vec<Found>) {
    found.retain_mut(|item| {
        if !item.detection.is_private_key() {
            return true;
        }
        let from = lines.get(item.line - 1..).unwrap_or_default();
        let begin = from
            .iter()
            .take(LINES_TO_KEY)
            .position(|line| line.contains("PRIVATE KEY"));
        item.value = begin.map(|at| pem_block(&from[at..])).unwrap_or_default();
        has_key_body(&item.value)
    });
}

/// Whether key material follows the `BEGIN` line, as base64 lines or with `\n` escapes.
pub fn has_key_body(block: &str) -> bool {
    let text = block.replace("\\n", "\n").replace("\\r", "");
    let after = text.split_once("PRIVATE KEY");
    let Some((_, body)) = after.and_then(|(_, rest)| rest.split_once("-----")) else {
        return false;
    };
    body.lines()
        .take_while(|line| !line.contains("-----END"))
        .flat_map(|line| line.split(['"', '\'', '`', ',', ' ']))
        .any(|word| {
            let base64 = |byte: u8| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte);
            word.len() >= MIN_KEY_LINE && word.bytes().all(base64)
        })
}

/// The PEM block that starts on the first line, up to and including its `END` line.
fn pem_block(lines: &[&str]) -> String {
    let mut block = Vec::new();
    for line in lines.iter().take(MAX_PEM_LINES) {
        block.push(line.trim());
        // A key on one line, as in JSON, ends where it begins.
        if line.contains("-----END") {
            break;
        }
    }
    block.join("\n")
}

/// `_authToken` → `AUTH_TOKEN`, `aws_secret_access_key` → `AWS_SECRET_ACCESS_KEY`.
pub fn normalize_name(key: &str) -> String {
    let mut name = String::with_capacity(key.len() + 4);
    let mut after_lower = false;
    for character in key.chars() {
        if character.is_ascii_uppercase() && after_lower {
            name.push('_');
        }
        after_lower = character.is_ascii_lowercase() || character.is_ascii_digit();
        if character.is_ascii_alphanumeric() {
            name.push(character.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    name.trim_matches('_').to_owned()
}

#[cfg(test)]
mod tests {
    use envsift_crypto::encoding::b64url_encode;

    use super::*;

    fn stripe_live() -> String {
        format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc")
    }

    /// A made up value that looks generated.
    fn random() -> String {
        ["q7Rk2mXw", "9PzL4vNs", "T6hYb3Jd"].concat()
    }

    fn jwt(payload: &str) -> String {
        let header = b64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let body = b64url_encode(payload.as_bytes());
        format!("{header}.{body}.c2lnbmF0dXJlMDAw")
    }

    fn values(line: &str, names: Names) -> Vec<String> {
        let found = scan_text(line, names);
        found.into_iter().map(|item| item.value).collect()
    }

    #[test]
    fn finds_assignments() {
        let pairs = |line: &str| -> Vec<(String, String)> {
            assignments(line)
                .map(|item| (item.name.to_owned(), item.value.to_owned()))
                .collect()
        };
        let one = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
        assert_eq!(pairs("KEY=value"), one("KEY", "value"));
        assert_eq!(pairs("export K2=\"a b\""), one("K2", "a b"));
        assert_eq!(pairs("a_b = abc # x"), one("a_b", "abc"));
        assert_eq!(pairs("  tok: gho_x"), one("tok", "gho_x"));
        assert_eq!(pairs("- name: x"), one("name", "x"));
        assert_eq!(pairs("apiKey := \"v\""), one("apiKey", "v"));
        assert_eq!(pairs("'password' => 'v'"), one("password", "v"));
        assert_eq!(pairs("const token: string = `v`;"), one("token", "v"));
        assert_eq!(pairs("$secret = \"v\";"), one("secret", "v"));
        let json = pairs(r#"{"id":"1","apiKey":"v"}"#);
        assert_eq!(json.len(), 2);
        assert_eq!(json[1], ("apiKey".to_owned(), "v".to_owned()));
        assert_eq!(pairs("no separator").len(), 0);
        assert_eq!(pairs("KEY=").len(), 0);
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(normalize_name("//r/:_authToken"), "R___AUTH_TOKEN");
        assert_eq!(normalize_name("aws_secret_key"), "AWS_SECRET_KEY");
        assert_eq!(normalize_name("npmAuthToken"), "NPM_AUTH_TOKEN");
    }

    #[test]
    fn finds_provider_keys_once_per_line() {
        let key = stripe_live();
        let text = format!("# notes\nexport STRIPE_SECRET_KEY={key}\ncurl -u {key}: x\n");
        let found = scan_text(&text, Names::Settings);
        let lines: Vec<usize> = found.iter().map(|item| item.line).collect();
        assert_eq!(lines, vec![2, 3]);
        assert!(found.iter().all(|item| item.value == key));
        assert!(found.iter().all(|item| item.detection.live));
        assert_eq!(found[0].variable.as_deref(), Some("STRIPE_SECRET_KEY"));
    }

    #[test]
    fn source_needs_quotes_for_a_name_to_count() {
        let token = format!("{}{}", "0f3c9a77", "e21b4d5c");
        let text = format!("//registry.example.com/:_authToken={token}\npassword=changeme\n");
        assert_eq!(scan_text(&text, Names::Source).len(), 0);
        let found = scan_text(&text, Names::Settings);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 1);
        assert!(!found[0].detection.live);
        let quoted = format!("const authToken = \"{token}\";\n");
        assert_eq!(scan_text(&quoted, Names::Source).len(), 1);
    }

    #[test]
    fn code_that_names_a_secret_is_not_one() {
        for line in [
            "password = request.form['password']",
            "const token = await getAccessToken(user)",
            "apiKey: process.env.API_KEY,",
            "secretName: \"my-app-secrets\"",
            "const TOKEN_URL = \"https://auth.test/oauth2/token\"",
            "apiKey: \"OPENAI_API_KEY\"",
            "clientSecretField: \"client_secret\"",
            "NEXT_PUBLIC_MAPS_KEY=AbcdefghMapsQrst",
            "password: \"Enter your password\"",
            "token = user.profile.token",
            "const HOP_TOKEN_DOMAIN = \"gateway-hop-v1\"",
            "const MEDIA_TOKEN_HINT = \"@@@tracedMedia\"",
            "const TOKEN_SCOPE = \"https://ai.azure.test/.default\"",
            "case JsonToken::WHITESPACE:",
        ] {
            assert_eq!(values(line, Names::Settings).len(), 0, "{line}");
        }
    }

    #[test]
    fn finds_what_has_no_provider_format() {
        let secret = random();
        let url = format!("postgres://app:{secret}@db.acme.io:5432/app");
        let google = format!("AIza{}", "Sy7".repeat(12).split_at(35).0);
        let token = jwt(r#"{"sub":"42","role":"admin"}"#);
        for line in [
            format!("DATABASE_URL={url}"),
            format!("const key = \"{google}\";"),
            format!("Authorization: Bearer {secret}"),
            format!("session = \"{token}\""),
            format!("API_SECRET={secret}"),
            format!("index-url = https://me:{secret}@pypi.acme.io/simple"),
        ] {
            assert_eq!(values(&line, Names::Settings).len(), 1, "{line}");
        }
    }

    #[test]
    fn skips_allowed_lines_and_placeholders() {
        let key = stripe_live();
        let text = format!("KEY={key} # envsift:allow\nAPI_TOKEN=${{API_TOKEN}}\n");
        assert_eq!(scan_text(&text, Names::Settings).len(), 0);
        assert!(!plausible_credential("/home/me/.ssh/id"));
        assert!(!plausible_credential("xxxxxxxxxxxx"));
        assert!(!plausible_credential("your-api-key-here"));
        assert!(plausible_credential("hunter2hunter2"));
    }

    #[test]
    fn tells_random_values_from_words() {
        assert!(looks_random(&random()));
        assert!(looks_random(&"9f3a0c7e41b2d58a".repeat(2)));
        assert!(!looks_random("my-secret-key-12"));
        assert!(!looks_random("getUserAccessToken"));
        assert!(!looks_random("short1A"));
        assert!(is_distinctive("hunter2hunter2"));
        assert!(is_distinctive("SuperPassword"));
        assert!(!is_distinctive("provider"));
    }

    #[test]
    fn reads_url_logins() {
        let login = url_login("redis://:s3cr3t-pass@[::1]:6379/0").unwrap();
        assert_eq!(login.user, "");
        assert_eq!(login.password, "s3cr3t-pass");
        assert_eq!(login.host, "::1");
        assert!(is_local_host(login.host));
        assert!(is_local_host("db"));
        assert!(is_local_host("api.example.com"));
        assert!(!is_local_host("db.acme.io"));
        assert!(!is_local_host("10.1.2.3"));
        assert!(is_weak_password("postgres", "postgres"));
        assert!(is_weak_password("app", "secret"));
        assert!(!is_weak_password("app", &random()));
        assert_eq!(url_login("https://github.com/a/b"), None);
    }

    #[test]
    fn reads_jwt_state() {
        assert_eq!(jwt_state(&jwt(r#"{"sub":"1"}"#)), Jwt::Usable);
        assert_eq!(jwt_state(&jwt(r#"{"exp":1000000000}"#)), Jwt::Expired);
        assert_eq!(jwt_state(&jwt(r#"{"exp":32000000000}"#)), Jwt::Usable);
        let sample = jwt(r#"{"sub":"1234567890","name":"John Doe"}"#);
        assert_eq!(jwt_state(&sample), Jwt::Example);
    }

    #[test]
    fn fakes_from_the_proxy_are_harmless() {
        let real = random();
        let fake = envsift_proxy::fake_for(None, &real).unwrap();
        assert!(is_harmless(&fake));
        assert!(is_harmless(&format!(
            "postgres://app:{fake}@db.acme.io/app"
        )));
        assert!(!is_harmless(&real));
    }

    #[test]
    fn test_keys_do_not_block() {
        let key = format!("sk_{}_{}", "test", "4eC39HqLyjWDarjtT1zdp7dc");
        let found = scan_text(&format!("STRIPE_KEY={key}"), Names::Settings);
        assert_eq!(found.len(), 1);
        assert!(!found[0].detection.live);
        assert!(found[0].detection.test);
    }

    #[test]
    fn counts_a_service_account_only_with_its_key() {
        let begin = format!("-----BEGIN {} KEY-----", "PRIVATE");
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj".repeat(2);
        let head = "{\n  \"type\": \"service_account\",\n  \"project_id\": \"demo\",\n";
        let key = format!("{begin}\\n{body}\\n-----END PRIVATE KEY-----\\n");
        let file = format!("{head}  \"private_key\": \"{key}\"\n}}\n");
        let found = scan_text(&file, Names::Settings);
        assert_eq!(found.len(), 2);
        for item in found {
            assert!(item.detection.is_private_key());
            assert!(item.value.contains(&body));
        }
        let form = "placeholder='{\"type\": \"service_account\", ...}'\n";
        let form = format!("{head}  \"private_key\": \"<private_key>\"\n}}\n{form}");
        assert_eq!(scan_text(&form, Names::Settings).len(), 0);
    }

    #[test]
    fn uses_the_whole_pem_block() {
        let begin = format!("-----BEGIN {} KEY-----", "PRIVATE");
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj".repeat(2);
        let text = format!("x\n{begin}\n{body}\nBBBB\n-----END PRIVATE KEY-----\ny\n");
        let found = scan_text(&text, Names::Settings);
        assert_eq!(found.len(), 1);
        assert!(found[0].value.contains("BBBB"));
        let escaped = format!("\"key\": \"{begin}\\n{body}\\n-----END PRIVATE KEY-----\"\n");
        assert_eq!(scan_text(&escaped, Names::Settings).len(), 1);
        let code = format!("if line.starts_with(\"{begin}\") {{\n    return parse(all);\n}}\n");
        let blank = format!("KEY=\"{begin}\n...\n-----END PRIVATE KEY-----\"\n");
        for empty in [code, blank] {
            assert_eq!(scan_text(&empty, Names::Settings).len(), 0, "{empty}");
        }
        assert!(found[0].detection.is_private_key());
        assert!(found[0].detection.live);
    }

    #[test]
    fn keeps_real_keys_that_hold_a_sample_word() {
        let random = "q7Rk2mXw9PzL4vNsT6hYb3Jd".repeat(2);
        for key in [
            format!("sb_{}_{random}", "secret"),
            format!("{}_{}", "secret", random.split_at(43).0),
        ] {
            assert!(!is_sample(&key), "{key}");
        }
        assert!(is_sample(&format!(
            "xoxb-{}-bot-{}-12345",
            "secret", "token"
        )));
    }

    #[test]
    fn leaves_samples_and_ids_alone() {
        let aws = format!("AKIA{}", "IOSFODNN7EXAMPLE");
        let slack = format!("xoxb-{}-{}", "test", "token");
        let uuid = ["1b4e28ba", "2fa1", "11d2", "883f", "0016d3cca427"].join("-");
        let address = format!("0x{}", "5aAeb6053F3E94C9".repeat(3).split_at(40).0);
        for line in [
            format!("AWS_ACCESS_KEY_ID={aws}"),
            format!("SLACK_BOT_TOKEN={slack}"),
            format!("tokenAddress = \"{address}\""),
            format!("nextPageToken: \"{}\"", random()),
            "access_token: \"トークンの有効期限が切れています\"".to_owned(),
        ] {
            assert_eq!(values(&line, Names::Settings).len(), 0, "{line}");
        }
        let line = format!("token = \"{uuid}\"");
        assert_eq!(values(&line, Names::Source).len(), 0);
        assert_eq!(values(&line, Names::Settings).len(), 1);
    }

    #[test]
    fn leaves_numbers_words_and_filler_alone() {
        let filler = format!("sk-proj-{}1234", "abcdefghijklmnopqrstuvwxyz");
        let zeros = format!("whsec_{}", "0".repeat(28));
        for line in [
            "\"cached_content_token_count\": 0.0375e-6,",
            "POSTGRES_PASSWORD=${DB_PASSWORD:-difyai123456}",
        ] {
            assert_eq!(values(line, Names::Settings).len(), 0, "{line}");
        }
        for line in [
            "credentials = {\"api_key\": \"resolved-by-caller\"}".to_owned(),
            "SOURCE_SECRET_REF_CONFLICT: 'taskFailure.conflict',".to_owned(),
            format!("key: \"{filler}\""),
            format!("content: \"{zeros}\""),
        ] {
            assert_eq!(values(&line, Names::Source).len(), 0, "{line}");
        }
        assert!(has_random_run(&random()));
        assert!(!has_random_run("fake-access-token-001"));
    }

    #[test]
    fn reads_powershell_assignments() {
        let line = format!("$env:API_SECRET = \"{}\"", random());
        assert_eq!(values(&line, Names::Settings), [random()]);
    }

    #[test]
    fn keeps_a_line_of_many_findings_short() {
        let pairs: Vec<String> = (0..300)
            .map(|n| format!("\"token\": \"q7Rk2mXw9PzL4vNs{n:04}\", "))
            .collect();
        assert_eq!(values(&pairs.concat(), Names::Settings).len(), MAX_PER_LINE);
    }

    #[test]
    fn classifies_lone_values() {
        let detection = classify_value(&stripe_live(), "x").unwrap();
        assert_eq!(detection.provider.as_deref(), Some("Stripe"));
        let generic = classify_value("s3cr3t-Passw0rd", "Git credential").unwrap();
        assert_eq!(generic.label, "Git credential");
        assert_eq!(classify_value("short", "x"), None);
        assert!(classify_stored("short", "x").is_some());
        assert_eq!(classify_stored("${TOKEN}", "x"), None);
    }
}
