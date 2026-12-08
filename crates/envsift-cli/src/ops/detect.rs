//! Secret detection in config files, shell history and staged files, on top of the shared
//! secret rules.
//!
//! Lines are checked two ways: assignments (`KEY=value`, `key = value`, `key: value`) classify
//! the value with the rules for that name, and the whole line is searched for provider keys.
//! Values are only kept in memory long enough to fingerprint and mask them.

use envsift_core::rules::{SecretRule, Severity, rules};
use envsift_core::shape::KeyMode;

/// A line containing this marker is never reported.
pub const ALLOW_MARKER: &str = "envsift:allow";

/// Id of the PEM private key rule. Its match is only the `BEGIN` line, so the whole block is
/// used as the value.
pub const PRIVATE_KEY_RULE: &str = "private-key";

/// Values shorter than this are never reported as generic credentials.
const MIN_CREDENTIAL_LEN: usize = 8;

/// Longest PEM block read after a `BEGIN` line.
const MAX_PEM_LINES: usize = 200;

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
            revoke_url: None,
        }
    }

    /// Whether this is a private key (displayed without any of its characters).
    pub fn is_private_key(&self) -> bool {
        self.rule_id.as_deref() == Some(PRIVATE_KEY_RULE)
    }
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
}

/// Finds secrets line by line. With `credentials`, values of secret-looking names (`password`,
/// `_authToken`) count even when no provider rule matches.
pub fn scan_text(text: &str, credentials: bool) -> Vec<Found> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.contains(ALLOW_MARKER) {
            continue;
        }
        let start = found.len();
        scan_line(line, index + 1, credentials, &mut found);
        for item in &mut found[start..] {
            if item.detection.is_private_key() {
                item.value = pem_block(&lines[index..]);
            }
        }
    }
    found
}

/// Classifies the value of a variable (for parsed `.env` entries).
pub fn classify_entry(name: &str, value: &str) -> Option<Detection> {
    rules()
        .find_named(name, value)
        .into_iter()
        .find(|found| found.rule.is_secret())
        .map(|found| Detection::from_rule(found.rule))
}

/// Classifies a lone value: a provider rule, else a generic credential with `label` when the
/// value looks like one.
pub fn classify_value(value: &str, label: &str) -> Option<Detection> {
    let rule = rules()
        .find(value)
        .into_iter()
        .find(|found| found.rule.is_secret());
    match rule {
        Some(found) => Some(Detection::from_rule(found.rule)),
        None => plausible_credential(value).then(|| Detection::credential(label)),
    }
}

fn scan_line(line: &str, number: usize, credentials: bool, found: &mut Vec<Found>) {
    let rules = rules();
    if let Some((key, value)) = split_assignment(line) {
        let name = normalize_name(key);
        for hit in rules.find_named(&name, value) {
            if hit.rule.is_secret() {
                let detection = Detection::from_rule(hit.rule);
                let text = &value[hit.start..hit.end];
                push(found, detection, text, Some(key), number);
            }
        }
        let none_yet = found.last().is_none_or(|last| last.line != number);
        if credentials && none_yet && rules.is_secret_name(&name) && plausible_credential(value) {
            let detection = Detection::credential(format!("Credential ({key})"));
            push(found, detection, value, Some(key), number);
        }
    }
    for hit in rules.find(line) {
        if hit.rule.is_secret() {
            let detection = Detection::from_rule(hit.rule);
            let text = &line[hit.start..hit.end];
            push(found, detection, text, None, number);
        }
    }
}

/// Adds a finding unless the same value was already found on this line.
fn push(
    found: &mut Vec<Found>,
    detection: Detection,
    value: &str,
    key: Option<&str>,
    line: usize,
) {
    let duplicate = found
        .iter()
        .rev()
        .take_while(|item| item.line == line)
        .any(|item| item.value == value || item.value.contains(value));
    if duplicate || value.is_empty() {
        return;
    }
    found.push(Found {
        detection,
        value: value.to_owned(),
        variable: key.map(str::to_owned),
        line,
    });
}

/// The PEM block that starts on the first line, up to and including its `END` line.
fn pem_block(lines: &[&str]) -> String {
    let mut block = Vec::new();
    for line in lines.iter().take(MAX_PEM_LINES) {
        block.push(line.trim());
        if block.len() > 1 && line.contains("-----END") {
            break;
        }
    }
    block.join("\n")
}

/// Splits `KEY=value`, `key = value` or `key: value` into the key and the value.
///
/// The key is the last word before the separator (`export KEY=value` gives `KEY`), and the value
/// is the quoted string or the first word after it.
pub fn split_assignment(line: &str) -> Option<(&str, &str)> {
    let equals = line.find('=');
    let colon = line.find(": ");
    let (position, width) = match (equals, colon) {
        (Some(equals), Some(colon)) if colon < equals => (colon, 2),
        (Some(equals), _) => (equals, 1),
        (None, Some(colon)) => (colon, 2),
        (None, None) => return None,
    };
    let key = line[..position].split_whitespace().last()?;
    let key = key
        .trim_start_matches(['-', '"', '\''])
        .trim_end_matches(['"', '\'']);
    let value = unquote(line[position + width..].trim());
    (!key.is_empty() && !value.is_empty()).then_some((key, value))
}

fn unquote(text: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(rest) = text.strip_prefix(quote) {
            return rest.find(quote).map_or(rest, |end| &rest[..end]);
        }
    }
    let word = text.split_whitespace().next().unwrap_or_default();
    word.trim_end_matches([';', ','])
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

/// Whether a value could be a real password or token rather than a placeholder or a path.
pub fn plausible_credential(value: &str) -> bool {
    let value = value.trim();
    let placeholder = value.starts_with(['$', '<', '%', '/', '~', '.', '{', '['])
        || value.chars().any(char::is_whitespace)
        || matches!(value, "true" | "false" | "null" | "none");
    let first = value.chars().next();
    let repeated = value.chars().all(|character| Some(character) == first);
    value.chars().count() >= MIN_CREDENTIAL_LEN
        && !placeholder
        && !repeated
        && !rules().is_weak_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripe_live() -> String {
        format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc")
    }

    #[test]
    fn splits_assignments() {
        assert_eq!(split_assignment("KEY=value"), Some(("KEY", "value")));
        assert_eq!(split_assignment("export K=\"a b\""), Some(("K", "a b")));
        assert_eq!(split_assignment("a_b = abc # x"), Some(("a_b", "abc")));
        assert_eq!(split_assignment("  tok: gho_x"), Some(("tok", "gho_x")));
        assert_eq!(split_assignment("- name: x"), Some(("name", "x")));
        assert_eq!(split_assignment("no separator"), None);
        assert_eq!(split_assignment("KEY="), None);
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
        let found = scan_text(&text, false);
        let lines: Vec<usize> = found.iter().map(|item| item.line).collect();
        assert_eq!(lines, vec![2, 3]);
        assert!(found.iter().all(|item| item.value == key));
        assert!(found.iter().all(|item| item.detection.live));
        assert_eq!(found[0].variable.as_deref(), Some("STRIPE_SECRET_KEY"));
    }

    #[test]
    fn finds_credentials_by_name_only_when_asked() {
        let token = format!("{}{}", "0f3c9a77", "e21b4d5c");
        let text = format!("//registry.example.com/:_authToken={token}\npassword=changeme\n");
        assert!(scan_text(&text, false).first().is_none());
        let found = scan_text(&text, true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 1);
        assert!(!found[0].detection.live);
    }

    #[test]
    fn skips_allowed_lines_and_placeholders() {
        let key = stripe_live();
        let text = format!("KEY={key} # envsift:allow\nAPI_TOKEN=${{API_TOKEN}}\n");
        assert!(scan_text(&text, true).first().is_none());
        assert!(!plausible_credential("/home/me/.ssh/id"));
        assert!(!plausible_credential("xxxxxxxxxxxx"));
        assert!(plausible_credential("hunter2hunter2"));
    }

    #[test]
    fn test_keys_do_not_block() {
        let key = format!("sk_{}_{}", "test", "4eC39HqLyjWDarjtT1zdp7dc");
        let found = scan_text(&format!("STRIPE_KEY={key}"), false);
        assert_eq!(found.len(), 1);
        assert!(!found[0].detection.live);
    }

    #[test]
    fn uses_the_whole_pem_block() {
        let begin = format!("-----BEGIN {} KEY-----", "PRIVATE");
        let text = format!("x\n{begin}\nAAAA\nBBBB\n-----END PRIVATE KEY-----\ny\n");
        let found = scan_text(&text, false);
        assert_eq!(found.len(), 1);
        assert!(found[0].value.contains("BBBB"));
        assert!(found[0].detection.is_private_key());
        assert!(found[0].detection.live);
    }

    #[test]
    fn classifies_lone_values() {
        let detection = classify_value(&stripe_live(), "x").unwrap();
        assert_eq!(detection.provider.as_deref(), Some("Stripe"));
        let generic = classify_value("s3cr3t-Passw0rd", "Git credential").unwrap();
        assert_eq!(generic.label, "Git credential");
        assert_eq!(classify_value("short", "x"), None);
    }
}
