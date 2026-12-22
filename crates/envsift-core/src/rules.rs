//! Secret detection rules and known variables shared with the website.
//!
//! The rules live in `packages/rules/secret-rules.json`. They are compiled once, on first use.
//! A [`RegexSet`] of each rule's keywords runs first, so only rules whose keywords appear in
//! the text run their full pattern.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

use crate::shape::{KeyMode, jwt_payload};

/// Raw `packages/rules/secret-rules.json`.
pub const SECRET_RULES_JSON: &str = include_str!("../../../packages/rules/secret-rules.json");

/// Raw `packages/rules/known-vars.json`.
pub const KNOWN_VARS_JSON: &str = include_str!("../../../packages/rules/known-vars.json");

/// Version of the secret rules format this crate understands.
pub const SECRET_RULES_VERSION: u64 = 1;

static RULES: LazyLock<Rules> =
    LazyLock::new(|| Rules::from_json(SECRET_RULES_JSON).unwrap_or_default());

static KNOWN_VARS: LazyLock<Vec<KnownVar>> = LazyLock::new(|| {
    serde_json::from_str::<KnownVarsFile>(KNOWN_VARS_JSON)
        .map(|file| file.variables)
        .unwrap_or_default()
});

/// How serious a finding or a leaked secret is. Sorts from most to least serious.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

impl Severity {
    /// Lowercase name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Info => "info",
        }
    }
}

/// A variable name prefix that frameworks expose to client code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicPrefix {
    /// For example `NEXT_PUBLIC_`.
    pub prefix: String,
    /// Framework id, for example `next`.
    pub framework: String,
}

/// Why a proxy cannot put a key into a request on its way out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unswappable {
    /// The program computes signatures with it, so the key itself is never sent.
    Signing,
    /// It is used to open a database or queue connection, not a web request.
    Connection,
    /// It names a key, and the secret half is another value.
    Identifier,
}

/// One compiled secret rule.
#[derive(Debug, Clone)]
pub struct SecretRule {
    /// Stable id, for example `stripe-live-secret`.
    pub id: String,
    /// Who issued the secret, for example `Stripe`.
    pub provider: String,
    /// Human readable name.
    pub label: String,
    /// The pattern as written in the JSON file.
    pub pattern: String,
    /// Live or test key, when the provider distinguishes them.
    pub mode: Option<KeyMode>,
    /// How bad a leak is. `Info` marks values that are public by design.
    pub severity: Severity,
    /// Where to revoke or rotate the secret.
    pub revoke_url: Option<String>,
    /// Provider documentation.
    pub docs_url: Option<String>,
    /// Literal strings that every match contains.
    pub keywords: Vec<String>,
    /// When not empty, the rule only applies to values of these variables.
    pub names: Vec<String>,
    /// JWT claims a match must carry (for JWT based keys).
    pub jwt_claims: BTreeMap<String, String>,
    /// A generic shape (JWT, PEM, database URL) rather than a provider key.
    pub generic: bool,
    /// Hosts the provider's documentation tells you to send the key to. `{claim}` stands for a
    /// claim of the key when it is a JWT; see [`SecretRule::hosts_for`]. Never a wildcard: on a
    /// domain where every customer has a host, the wrong one would receive the key.
    pub hosts: Vec<String>,
    /// Variables that hold the address of the project the key belongs to, for keys that do not
    /// say it themselves. Whoever can change those variables chooses the host, so a person has
    /// to confirm it.
    pub host_vars: Vec<String>,
    /// Where in a request the key belongs: `header:<name>`, `query:<name>`, `path`, `body`, or
    /// `message:<field>` for a field of a JSON message on a WebSocket. Empty means the
    /// `Authorization` header.
    pub sent_in: Vec<String>,
    /// Why the key cannot be swapped into a request.
    pub unswappable: Option<Unswappable>,
    regex: Regex,
}

impl SecretRule {
    /// The compiled pattern.
    pub fn regex(&self) -> &Regex {
        &self.regex
    }

    /// Whether a leak of this value matters (everything but `info` rules).
    pub fn is_secret(&self) -> bool {
        self.severity != Severity::Info
    }

    /// The hosts `value` may be sent to, with JWT claims filled in. A host whose claim is
    /// missing or is not a plain host label is left out.
    pub fn hosts_for(&self, value: &str) -> Vec<String> {
        self.hosts
            .iter()
            .filter_map(|host| {
                let Some((before, rest)) = host.split_once('{') else {
                    return Some(host.clone());
                };
                let (claim, after) = rest.split_once('}')?;
                let payload = jwt_payload(value)?;
                let label = payload.get(claim)?.as_str()?;
                let plain = !label.is_empty()
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
                plain.then(|| format!("{before}{label}{after}"))
            })
            .collect()
    }

    fn applies_to(&self, name: &str) -> bool {
        self.names
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(name))
    }

    fn claims_match(&self, token: &str) -> bool {
        if self.jwt_claims.is_empty() {
            return true;
        }
        let Some(payload) = jwt_payload(token) else {
            return false;
        };
        self.jwt_claims.iter().all(|(claim, expected)| {
            payload.get(claim).and_then(serde_json::Value::as_str) == Some(expected.as_str())
        })
    }
}

/// A secret found in text.
#[derive(Debug, Clone, Copy)]
pub struct SecretMatch<'a> {
    /// The rule that matched.
    pub rule: &'a SecretRule,
    /// Byte offset where the match starts.
    pub start: usize,
    /// Byte offset where the match ends.
    pub end: usize,
}

/// The rules file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum RulesError {
    /// The JSON is invalid.
    #[error("invalid rules JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The file has a version this crate does not understand.
    #[error("unsupported rules version {0}")]
    Version(u64),
    /// A pattern does not compile.
    #[error("rule {id} has an invalid pattern: {source}")]
    Pattern {
        /// Rule id.
        id: String,
        /// Compile error.
        #[source]
        source: regex::Error,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesFile {
    version: u64,
    rules: Vec<RuleDefinition>,
    #[serde(default)]
    generic_names: Vec<String>,
    #[serde(default)]
    weak_values: Vec<String>,
    #[serde(default)]
    public_prefixes: Vec<PublicPrefix>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleDefinition {
    id: String,
    provider: String,
    label: String,
    pattern: String,
    #[serde(default)]
    mode: Option<KeyMode>,
    severity: Severity,
    #[serde(default)]
    revoke_url: Option<String>,
    #[serde(default)]
    docs_url: Option<String>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    jwt_claims: BTreeMap<String, String>,
    #[serde(default)]
    generic: bool,
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    host_vars: Vec<String>,
    #[serde(default)]
    sent_in: Vec<String>,
    #[serde(default)]
    unswappable: Option<Unswappable>,
}

impl RuleDefinition {
    fn compile(self) -> Result<SecretRule, RulesError> {
        let regex = Regex::new(&self.pattern).map_err(|source| RulesError::Pattern {
            id: self.id.clone(),
            source,
        })?;
        Ok(SecretRule {
            id: self.id,
            provider: self.provider,
            label: self.label,
            pattern: self.pattern,
            mode: self.mode,
            severity: self.severity,
            revoke_url: self.revoke_url,
            docs_url: self.docs_url,
            keywords: self.keywords,
            names: self.names,
            jwt_claims: self.jwt_claims,
            generic: self.generic,
            hosts: self.hosts,
            host_vars: self.host_vars,
            sent_in: self.sent_in,
            unswappable: self.unswappable,
            regex,
        })
    }
}

/// The compiled secret rules plus the shared name and value lists.
#[derive(Debug, Clone)]
pub struct Rules {
    /// Format version of the rules file.
    pub version: u64,
    /// Rules in priority order: specific rules come before generic ones.
    pub rules: Vec<SecretRule>,
    /// Name fragments that mark a variable as secret, for example `TOKEN`.
    pub generic_names: Vec<String>,
    /// Placeholder values that should never be used for a secret.
    pub weak_values: Vec<String>,
    /// Prefixes that frameworks expose to client code.
    pub public_prefixes: Vec<PublicPrefix>,
    prefilter: RegexSet,
    prefiltered: Vec<usize>,
    unfiltered: Vec<usize>,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            version: SECRET_RULES_VERSION,
            rules: Vec::new(),
            generic_names: Vec::new(),
            weak_values: Vec::new(),
            public_prefixes: Vec::new(),
            prefilter: RegexSet::empty(),
            prefiltered: Vec::new(),
            unfiltered: Vec::new(),
        }
    }
}

impl Rules {
    /// Parses and compiles a rules file.
    pub fn from_json(json: &str) -> Result<Self, RulesError> {
        let file: RulesFile = serde_json::from_str(json)?;
        if file.version != SECRET_RULES_VERSION {
            return Err(RulesError::Version(file.version));
        }
        let rules = file
            .rules
            .into_iter()
            .map(RuleDefinition::compile)
            .collect::<Result<Vec<_>, _>>()?;

        let mut keyword_patterns = Vec::new();
        let mut prefiltered = Vec::new();
        let mut unfiltered = Vec::new();
        for (index, rule) in rules.iter().enumerate() {
            if !rule.names.is_empty() {
                continue;
            }
            if rule.keywords.is_empty() {
                unfiltered.push(index);
            } else {
                let escaped: Vec<String> = rule.keywords.iter().map(|k| regex::escape(k)).collect();
                keyword_patterns.push(escaped.join("|"));
                prefiltered.push(index);
            }
        }
        let prefilter = RegexSet::new(keyword_patterns).map_err(|source| RulesError::Pattern {
            id: "keywords".to_owned(),
            source,
        })?;

        Ok(Self {
            version: file.version,
            rules,
            generic_names: file.generic_names,
            weak_values: file.weak_values,
            public_prefixes: file.public_prefixes,
            prefilter,
            prefiltered,
            unfiltered,
        })
    }

    /// The rule with this id.
    pub fn rule(&self, id: &str) -> Option<&SecretRule> {
        self.rules.iter().find(|rule| rule.id == id)
    }

    /// Finds secrets in free text. Rules limited to variable names are skipped; use
    /// [`Rules::find_named`] for the value of a known variable.
    ///
    /// When matches overlap, the earlier rule in the file wins, so a Supabase service role key
    /// is reported as that and not as a generic JWT.
    pub fn find(&self, text: &str) -> Vec<SecretMatch<'_>> {
        let mut candidates = self.unfiltered.clone();
        candidates.extend(
            self.prefilter
                .matches(text)
                .iter()
                .map(|set_index| self.prefiltered[set_index]),
        );
        candidates.sort_unstable();

        let mut found: Vec<SecretMatch<'_>> = Vec::new();
        for index in candidates {
            let rule = &self.rules[index];
            for hit in rule.regex.find_iter(text) {
                let overlaps = found
                    .iter()
                    .any(|kept| hit.start() < kept.end && kept.start < hit.end());
                if !overlaps && rule.claims_match(hit.as_str()) {
                    found.push(SecretMatch {
                        rule,
                        start: hit.start(),
                        end: hit.end(),
                    });
                }
            }
        }
        found.sort_by_key(|found| found.start);
        found
    }

    /// Classifies the value of a variable: rules limited to this name first, then every other
    /// rule.
    pub fn find_named(&self, name: &str, value: &str) -> Vec<SecretMatch<'_>> {
        let mut found: Vec<SecretMatch<'_>> = self
            .rules
            .iter()
            .filter(|rule| rule.applies_to(name) && rule.regex.is_match(value))
            .map(|rule| SecretMatch {
                rule,
                start: 0,
                end: value.len(),
            })
            .collect();
        found.extend(self.find(value));
        found
    }

    /// The first provider rule (not a generic shape) that matches a variable's value.
    pub fn provider_rule(&self, name: &str, value: &str) -> Option<&SecretRule> {
        self.find_named(name, value)
            .into_iter()
            .map(|found| found.rule)
            .find(|rule| !rule.generic)
    }

    /// Whether a variable's value matches a rule for something that must stay secret.
    pub fn is_secret_value(&self, name: &str, value: &str) -> bool {
        self.find_named(name, value)
            .iter()
            .any(|found| found.rule.is_secret())
    }

    /// Whether the name looks like it holds a secret, for example `STRIPE_SECRET_KEY`.
    ///
    /// A generic name matches when it appears between underscores or at either end.
    pub fn is_secret_name(&self, name: &str) -> bool {
        let upper = name.to_ascii_uppercase();
        self.generic_names
            .iter()
            .any(|generic| contains_segment(&upper, generic))
    }

    /// Whether the value is a well known placeholder (case insensitive).
    pub fn is_weak_value(&self, value: &str) -> bool {
        let value = value.trim();
        self.weak_values
            .iter()
            .any(|weak| weak.eq_ignore_ascii_case(value))
    }

    /// The public prefix of a variable name, when a framework exposes it to client code.
    pub fn public_prefix(&self, name: &str) -> Option<&PublicPrefix> {
        self.public_prefixes
            .iter()
            .find(|prefix| name.starts_with(&prefix.prefix))
    }
}

/// Whether `segment` appears in `name` bounded by `_` or the ends of the name.
pub(crate) fn contains_segment(name: &str, segment: &str) -> bool {
    name.match_indices(segment).any(|(start, _)| {
        let end = start + segment.len();
        let before_ok = start == 0 || name.as_bytes()[start - 1] == b'_';
        let after_ok = end == name.len() || name.as_bytes()[end] == b'_';
        before_ok && after_ok
    })
}

/// The shared secret rules, compiled on first use.
pub fn rules() -> &'static Rules {
    &RULES
}

/// Finds secrets in free text with the shared rules.
pub fn detect_secrets(text: &str) -> Vec<SecretMatch<'static>> {
    rules().find(text)
}

/// Finds secrets in the value of a named variable with the shared rules.
pub fn detect_named(name: &str, value: &str) -> Vec<SecretMatch<'static>> {
    rules().find_named(name, value)
}

/// What envsift knows about a common variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownVar {
    /// Variable name.
    pub name: String,
    /// Service or framework that uses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// What the variable is for.
    pub description: String,
    /// Where to get a value or read more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    /// Pattern a valid value matches (Rust `regex` and JavaScript compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// How to generate a value, for example `base64:32` or `hex:16`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate: Option<String>,
    /// Whether the value is a secret.
    #[serde(default)]
    pub sensitive: bool,
}

#[derive(Debug, Deserialize)]
struct KnownVarsFile {
    variables: Vec<KnownVar>,
}

/// Every known variable from `packages/rules/known-vars.json`.
pub fn known_vars() -> &'static [KnownVar] {
    &KNOWN_VARS
}

/// The known variable with this exact name.
pub fn known_var(name: &str) -> Option<&'static KnownVar> {
    known_vars().iter().find(|known| known.name == name)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};

    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::*;

    const SAMPLES_JSON: &str = include_str!("../../../fixtures/rules/secret-samples.json");

    #[derive(Debug, Deserialize)]
    struct SamplesFile {
        samples: Vec<Sample>,
    }

    #[derive(Debug, Deserialize)]
    struct Sample {
        rule: String,
        #[serde(default)]
        name: Option<String>,
        positive: Vec<String>,
        negative: Vec<String>,
    }

    /// Expands `<c*N>` and `<jwt:{...}>` templates from the samples file.
    fn expand(template: &str) -> String {
        let mut out = String::new();
        let mut rest = template;
        while let Some(start) = rest.find('<') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let end = after.find('>').unwrap();
            let token = &after[..end];
            if let Some(payload) = token.strip_prefix("jwt:") {
                out.push_str(&fake_jwt(payload));
            } else {
                let (character, count) = token.split_once('*').unwrap();
                let count: usize = count.parse().unwrap();
                out.push_str(&character.repeat(count));
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        out
    }

    fn fake_jwt(payload: &str) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(payload);
        format!("{header}.{body}.fakesignature0000")
    }

    fn matched_ids(sample: &Sample, value: &str) -> BTreeSet<String> {
        let found = match &sample.name {
            Some(name) => rules().find_named(name, value),
            None => rules().find(value),
        };
        found
            .into_iter()
            .map(|found| found.rule.id.clone())
            .collect()
    }

    #[test]
    fn every_rule_compiles() {
        let rules = Rules::from_json(SECRET_RULES_JSON).unwrap();
        assert_eq!(rules.version, SECRET_RULES_VERSION);
        assert!(rules.rules.len() >= 40);
        assert_eq!(rules.rules.len(), super::rules().rules.len());
        let ids: HashSet<&str> = rules.rules.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(ids.len(), rules.rules.len(), "rule ids must be unique");
    }

    #[test]
    fn every_rule_has_samples() {
        let samples: SamplesFile = serde_json::from_str(SAMPLES_JSON).unwrap();
        let covered: HashSet<&str> = samples.samples.iter().map(|s| s.rule.as_str()).collect();
        for rule in &rules().rules {
            let id = rule.id.as_str();
            assert!(covered.contains(id), "{id} needs samples");
        }
        for sample in &samples.samples {
            assert!(rules().rule(&sample.rule).is_some(), "{}", sample.rule);
            assert!(!sample.positive.is_empty(), "{} positive", sample.rule);
            assert!(!sample.negative.is_empty(), "{} negative", sample.rule);
        }
    }

    #[test]
    fn positive_samples_match() {
        let samples: SamplesFile = serde_json::from_str(SAMPLES_JSON).unwrap();
        for sample in &samples.samples {
            let rule = rules().rule(&sample.rule).unwrap();
            for template in &sample.positive {
                let value = expand(template);
                let ids = matched_ids(sample, &value);
                assert!(ids.contains(&sample.rule), "{template}: {ids:?}");
                let has_keyword = rule.keywords.is_empty()
                    || rule.keywords.iter().any(|k| value.contains(k.as_str()));
                assert!(has_keyword, "{template} lacks the keywords of {}", rule.id);
            }
        }
    }

    #[test]
    fn negative_samples_do_not_match() {
        let samples: SamplesFile = serde_json::from_str(SAMPLES_JSON).unwrap();
        for sample in &samples.samples {
            for template in &sample.negative {
                let value = expand(template);
                let ids = matched_ids(sample, &value);
                assert!(!ids.contains(&sample.rule), "{template} matched {ids:?}");
            }
        }
    }

    #[test]
    fn finds_secrets_in_free_text() {
        let stripe = expand("sk_live_<a*20>");
        let github = expand("ghp_<b*36>");
        let text = format!("STRIPE={stripe}\nGITHUB={github}\n");
        let found = detect_secrets(&text);
        let ids: Vec<&str> = found.iter().map(|found| found.rule.id.as_str()).collect();
        assert_eq!(ids, vec!["stripe-live-secret", "github-classic-token"]);
        assert_eq!(&text[found[0].start..found[0].end], stripe);
    }

    #[test]
    fn specific_jwt_rules_win_over_the_generic_one() {
        let token = expand(r#"<jwt:{"iss":"supabase","role":"service_role"}>"#);
        let found = detect_secrets(&token);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule.id, "supabase-service-role-key");
    }

    /// Every secret says where it may go or why it cannot be swapped. Only a JWT of unknown
    /// origin has neither.
    #[test]
    fn every_secret_has_hosts_or_a_reason() {
        for rule in rules().rules.iter().filter(|rule| rule.is_secret()) {
            let swappable = !rule.hosts.is_empty() || !rule.host_vars.is_empty();
            let id = rule.id.as_str();
            assert!(!(swappable && rule.unswappable.is_some()), "{id}");
            // Nobody knows where a JWT belongs, and Google has switched off the servers that took
            // the old messaging keys.
            let homeless = matches!(id, "jwt" | "firebase-cloud-messaging-key");
            assert!(swappable || rule.unswappable.is_some() || homeless, "{id}");
            for host in &rule.hosts {
                assert!(!host.contains('*'), "{id}: {host}");
            }
            for place in &rule.sent_in {
                let known = matches!(place.as_str(), "path" | "body")
                    || place.starts_with("header:")
                    || place.starts_with("query:")
                    || place.starts_with("message:");
                assert!(known, "{id}: {place}");
                assert_eq!(place, &place.to_ascii_lowercase(), "{id}");
            }
        }
    }

    #[test]
    fn hosts_can_name_a_jwt_claim() {
        let rule = rules().rule("supabase-service-role-key").unwrap();
        let token = expand(r#"<jwt:{"iss":"supabase","ref":"abcdefgh","role":"service_role"}>"#);
        assert_eq!(rule.hosts_for(&token), vec!["abcdefgh.supabase.co"]);
        // A claim that would point somewhere else is not a host label.
        let token = expand(r#"<jwt:{"iss":"supabase","ref":"evil.test/","role":"service_role"}>"#);
        assert_eq!(rule.hosts_for(&token).len(), 0);
        let stripe = rules().rule("stripe-live-secret").unwrap();
        assert!(stripe.hosts_for("x").contains(&"api.stripe.com".to_owned()));
    }

    #[test]
    fn provider_rules_win_over_shared_shapes() {
        // Clerk uses Stripe's prefixes, so the variable name decides.
        let key = expand("sk_live_<a*40>");
        let clerk = rules().provider_rule("CLERK_SECRET_KEY", &key).unwrap();
        assert_eq!(clerk.id, "clerk-live-secret-key");
        let stripe = rules().provider_rule("STRIPE_SECRET_KEY", &key).unwrap();
        assert_eq!(stripe.id, "stripe-live-secret");

        let url = expand("postgresql://app:npg_<a*12>@ep-demo.example.test/db");
        let found = detect_secrets(&url);
        let ids: Vec<&str> = found.iter().map(|found| found.rule.id.as_str()).collect();
        assert_eq!(ids, vec!["neon-database-password"]);
    }

    #[test]
    fn named_rules_only_apply_to_their_variable() {
        let value = expand("<A*24>");
        assert_eq!(detect_named("OTHER", &value).len(), 0);
        let found = detect_named("VERCEL_TOKEN", &value);
        assert_eq!(found[0].rule.id, "vercel-token");
        assert!(rules().is_secret_value("VERCEL_TOKEN", &value));
    }

    #[test]
    fn classifies_names_and_values() {
        let rules = rules();
        assert!(rules.is_secret_name("STRIPE_SECRET_KEY"));
        assert!(rules.is_secret_name("github_token"));
        assert!(rules.is_secret_name("OPENAI_API_KEY"));
        assert!(!rules.is_secret_name("TOKENIZER_URL"));
        assert!(!rules.is_secret_name("NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY"));
        assert!(rules.is_weak_value("ChangeMe"));
        assert!(!rules.is_weak_value("a-long-random-value"));
        let prefix = rules.public_prefix("NEXT_PUBLIC_API_URL").unwrap();
        assert_eq!(prefix.framework, "next");
        assert!(rules.public_prefix("PUBLIC_URL").is_some());
        assert!(rules.public_prefix("API_URL").is_none());
    }

    #[test]
    fn known_vars_are_valid() {
        let vars = known_vars();
        assert!(vars.len() >= 150, "expected about 150 known variables");
        let mut names = HashSet::new();
        for known in vars {
            let name = known.name.as_str();
            assert!(crate::text::is_env_name(name), "{name}");
            assert!(names.insert(name), "duplicate {name}");
            assert!(!known.description.is_empty(), "{name}");
            if let Some(format) = &known.format {
                assert!(Regex::new(format).is_ok(), "{name}: {format}");
            }
            if let Some(generate) = &known.generate {
                let (kind, size) = generate.split_once(':').unwrap();
                assert!(matches!(kind, "base64" | "hex"), "{generate}");
                assert!(size.parse::<usize>().is_ok(), "{generate}");
            }
        }
        let database = known_var("DATABASE_URL").unwrap();
        assert!(database.sensitive);
        assert!(known_var("NOT_A_KNOWN_VARIABLE").is_none());
    }

    #[test]
    fn rejects_bad_rule_files() {
        assert!(matches!(Rules::from_json("{"), Err(RulesError::Json(_))));
        let wrong_version = r#"{"version": 2, "rules": []}"#;
        let result = Rules::from_json(wrong_version);
        assert!(matches!(result, Err(RulesError::Version(2))));
        let bad_pattern = r#"{"version": 1, "rules": [{"id": "x", "provider": "p",
            "label": "l", "pattern": "(", "severity": "low"}]}"#;
        let result = Rules::from_json(bad_pattern);
        assert!(matches!(result, Err(RulesError::Pattern { .. })));
    }
}
