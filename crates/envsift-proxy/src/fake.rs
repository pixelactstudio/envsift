//! Making fake keys, and deciding which variables can have one.
//!
//! A fake keeps the length, the prefix and every character of the key that is not a letter or
//! digit, so format checks pass and every encoding of it is as long as that of the real key. The
//! rest is random. Its last characters also carry a checksum, which is how
//! [`is_fake`] tells a fake that ended up in a file or a commit from a key that leaked.

use std::fmt;

use envsift_core::rules::{SecretRule, Unswappable, rules};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::hosts::host_in;
use crate::keys::Places;

/// How many characters carry the checksum. Fewer random characters than this are not enough for
/// a fake either.
const CHECKED: usize = 16;
/// Each of those characters gives away the remainder of a division by this. It is small enough
/// that digits alone still have a choice, and every alphabet covers every remainder.
const REMAINDERS: u8 = 5;
/// Longest part after the prefix that names a kind of key rather than being random.
const MAX_KIND: usize = 5;
/// How far the kept start of a key may grow until the rest matches the provider's format.
const MAX_KEPT: usize = 64;

/// A key the program gets a fake for.
#[derive(Clone)]
pub struct FakeSecret {
    /// Name of the variable.
    pub name: String,
    /// The real key. Never handed to the program.
    pub real: Zeroizing<String>,
    /// What the program gets instead. As long as `real`.
    pub fake: String,
    /// Hosts the real key may be sent to: `api.example.com`, `*.example.com`, `host:8443`, or
    /// `http://localhost:3000` for a local service without TLS.
    pub hosts: Vec<String>,
    /// Hosts that were only read from another variable. The key stays fake there until
    /// [`FakeSecret::approve`] moves them to `hosts`.
    pub asked_hosts: Vec<AskedHost>,
    /// Where in a request the key may be put.
    pub places: Places,
}

/// A host that another variable says a key belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskedHost {
    /// The host, with the port unless it is 443.
    pub host: String,
    /// The variable it was read from.
    pub variable: String,
}

impl fmt::Display for AskedHost {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} (from {})", self.host, self.variable)
    }
}

impl FakeSecret {
    /// A fake for a key whose hosts the user named, allowed anywhere in a request to them.
    /// `None` when the value is too short or too regular to be faked.
    ///
    /// The hosts must come from a person. A file in the repository is not one: whoever can
    /// change it would choose who receives the key.
    pub fn new(name: &str, real: &str, hosts: Vec<String>) -> Option<Self> {
        Some(Self {
            name: name.to_owned(),
            real: Zeroizing::new(real.to_owned()),
            fake: fake_for(None, real)?,
            hosts,
            asked_hosts: Vec::new(),
            places: Places::anywhere(),
        })
    }

    /// Allows one of `asked_hosts`, after a person has agreed to it. `false` when the host is
    /// not one of them: an earlier approval does not cover a host that was changed since.
    pub fn approve(&mut self, host: &str) -> bool {
        let Some(index) = self.asked_hosts.iter().position(|asked| asked.host == host) else {
            return false;
        };
        self.hosts.push(self.asked_hosts.swap_remove(index).host);
        true
    }
}

/// What to do with a variable.
pub enum Plan {
    /// Give the program this fake.
    Fake(FakeSecret),
    /// A fake would not work, for this reason.
    Keep(Unfaked),
}

/// Why a variable cannot have a fake value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unfaked {
    /// The program signs with it (AWS, webhooks, tokens, private keys).
    Signing,
    /// It opens a database or queue connection.
    Connection,
    /// It names a key and is not the secret half of it.
    Identifier,
    /// It is public by design.
    Public,
    /// Nobody said which host it belongs to.
    UnknownHost,
    /// Too short or too regular for a fake that cannot be mistaken for something else.
    TooShort,
}

impl Unfaked {
    /// One plain sentence for a person.
    pub fn explain(self) -> &'static str {
        match self {
            Self::Signing => {
                "The program uses this value to sign, so a fake would give wrong signatures."
            }
            Self::Connection => {
                "This value opens a database or queue connection, which does not go through the \
                 proxy."
            }
            Self::Identifier => "This value only names a key. The secret part is another value.",
            Self::Public => "This value is public by design.",
            Self::UnknownHost => "EnvSift does not know which host this value belongs to.",
            Self::TooShort => "This value is too short to be replaced safely.",
        }
    }
}

/// Decides what to do with a variable, from the provider rules. `var` looks up other variables
/// of the same environment: the key of a Supabase project belongs to the host in `SUPABASE_URL`.
/// Such a host lands in [`FakeSecret::asked_hosts`], because whoever can write that variable
/// could name a host of their own. Without the variable there is no host at all, until a person
/// names one. A key that names its project itself ignores the variables.
pub fn plan(name: &str, value: &str, var: &dyn Fn(&str) -> Option<String>) -> Plan {
    let found = rules().find_named(name, value);
    // Part of a longer value, for example of a JSON document, is not a key by itself. Some keys
    // are longer than the part their rule describes.
    let whole = found
        .iter()
        .find(|found| found.start == 0 && value[found.end..].bytes().all(is_key_byte));
    let Some(rule) = whole.or(found.first()).map(|found| found.rule) else {
        return Plan::Keep(Unfaked::UnknownHost);
    };
    match rule.unswappable {
        Some(Unswappable::Signing) => return Plan::Keep(Unfaked::Signing),
        Some(Unswappable::Connection) => return Plan::Keep(Unfaked::Connection),
        Some(Unswappable::Identifier) => return Plan::Keep(Unfaked::Identifier),
        None if !rule.is_secret() => return Plan::Keep(Unfaked::Public),
        None => {}
    }
    let hosts = rule.hosts_for(value);
    let mut asked_hosts: Vec<AskedHost> = Vec::new();
    if hosts.is_empty() {
        for variable in &rule.host_vars {
            let Some(host) = var(variable).and_then(|text| host_in(&text)) else {
                continue;
            };
            if asked_hosts.iter().all(|asked| asked.host != host) {
                asked_hosts.push(AskedHost {
                    host,
                    variable: variable.clone(),
                });
            }
        }
    }
    // Without the variable the key stays fake everywhere. Whoever can take the variable away must
    // not get the real key for it.
    if (hosts.is_empty() && rule.host_vars.is_empty()) || whole.is_none() {
        return Plan::Keep(Unfaked::UnknownHost);
    }
    match fake_for(Some(rule), value) {
        Some(fake) => Plan::Fake(FakeSecret {
            name: name.to_owned(),
            real: Zeroizing::new(value.to_owned()),
            fake,
            hosts,
            asked_hosts,
            places: Places::from_rule(&rule.sent_in),
        }),
        None => Plan::Keep(Unfaked::TooShort),
    }
}

fn is_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'=')
}

/// A fake with the shape and length of `real`, different on every call. With a rule it also
/// matches the provider's format. `None` when `real` has too few letters and digits to replace.
pub fn fake_for(rule: Option<&SecretRule>, real: &str) -> Option<String> {
    let start = rule.map_or(0, |rule| {
        if !rule.jwt_claims.is_empty() {
            // Programs read the claims, which are no secret. The signature is what counts.
            return real.rfind('.').map_or(0, |dot| dot + 1);
        }
        let prefixes = rule.keywords.iter().map(String::as_str);
        prefixes
            .filter(|prefix| real.starts_with(prefix))
            .map(str::len)
            .max()
            .unwrap_or(0)
    });
    // A short first part says what kind of key it is: `xoxb-`, `sk-proj-`, `sk-ant-api03-`.
    let part = real[start..]
        .bytes()
        .take_while(u8::is_ascii_alphanumeric)
        .count();
    let start = if part <= MAX_KIND {
        start + part
    } else {
        start
    };
    // Keep a little more until the result matches the format.
    (start..real.len().min(start + MAX_KEPT))
        .filter(|kept| real.is_char_boundary(*kept))
        .find_map(|kept| match randomize(real, kept) {
            Some(fake) if fake == real => None,
            Some(fake) if rule.is_none_or(|rule| rule.regex().is_match(&fake)) => Some(Some(fake)),
            Some(_) => None,
            // Keeping more only leaves less to replace.
            None => Some(None),
        })
        .flatten()
}

/// Whether `value` was made by [`fake_for`], in this run or any other.
pub fn is_fake(value: &str) -> bool {
    let checked = checked_positions(value);
    let Some(first) = checked.first() else {
        return false;
    };
    let expected = remainders(&value.as_bytes()[..*first]);
    checked
        .iter()
        .zip(expected)
        .all(|(position, expected)| value.as_bytes()[*position] % REMAINDERS == expected)
}

/// Replaces the letters and digits after the first `kept` bytes.
fn randomize(real: &str, kept: usize) -> Option<String> {
    let checked = checked_positions(real);
    let first_checked = *checked.first()?;
    if first_checked < kept {
        return None;
    }
    let bytes = real.as_bytes();
    let mut fake = bytes[..kept].to_vec();
    let mut expected = None;
    let mut position = kept;
    while position < bytes.len() {
        if !bytes[position].is_ascii_alphanumeric() {
            fake.push(bytes[position]);
            position += 1;
            continue;
        }
        let run = bytes[position..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphanumeric())
            .count();
        let alphabet = alphabet_of(&bytes[position..position + run]);
        for _ in 0..run {
            let choices: Vec<u8> = if position < first_checked {
                alphabet.clone()
            } else {
                // Everything before the first checked character is final by now.
                let expected = expected
                    .get_or_insert_with(|| remainders(&fake).into_iter())
                    .next()?;
                let fits = |byte: &u8| byte % REMAINDERS == expected;
                alphabet.iter().copied().filter(fits).collect()
            };
            fake.push(pick(&choices)?);
            position += 1;
        }
    }
    String::from_utf8(fake).ok()
}

/// Positions of the last letters and digits of `value`, or none when there are not enough.
fn checked_positions(value: &str) -> Vec<usize> {
    let mut positions: Vec<usize> = value
        .bytes()
        .enumerate()
        .rev()
        .filter(|(_, byte)| byte.is_ascii_alphanumeric())
        .map(|(position, _)| position)
        .take(CHECKED)
        .collect();
    positions.reverse();
    if positions.len() < CHECKED {
        positions.clear();
    }
    positions
}

/// The checksum of the characters before the checked ones.
fn remainders(start: &[u8]) -> [u8; CHECKED] {
    let digest = Sha256::new()
        .chain_update(b"envsift fake key\0")
        .chain_update(start)
        .finalize();
    let mut remainders = [0u8; CHECKED];
    for (remainder, byte) in remainders.iter_mut().zip(digest) {
        *remainder = byte % REMAINDERS;
    }
    remainders
}

/// The letters and digits a part of a key is made of.
fn alphabet_of(part: &[u8]) -> Vec<u8> {
    let has = |class: fn(&u8) -> bool| part.iter().any(class);
    let (digits, lower, upper) = (
        has(u8::is_ascii_digit),
        has(u8::is_ascii_lowercase),
        has(u8::is_ascii_uppercase),
    );
    // Short parts look like hex by chance.
    let hex = part.len() >= 8 && lower != upper && part.iter().all(u8::is_ascii_hexdigit);
    let last = if hex { 5 } else { 25 };
    let mut alphabet = Vec::new();
    if digits || hex {
        alphabet.extend(b'0'..=b'9');
    }
    if lower {
        alphabet.extend(b'a'..=b'a' + last);
    }
    if upper {
        alphabet.extend(b'A'..=b'A' + last);
    }
    alphabet
}

fn pick(choices: &[u8]) -> Option<u8> {
    let count = u32::try_from(choices.len()).ok()?;
    let index = getrandom::u32().ok()?.checked_rem(count)?;
    choices.get(usize::try_from(index).ok()?).copied()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::*;

    /// Key bodies with every kind of character. Built here so that no scanner takes the test
    /// for a leak.
    const MIXED: &str = "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6kL9nP2rS5uV8xA1cD4fG7iM0";
    const HEX: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9";

    fn jwt(payload: &str) -> String {
        let part = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let header = part(r#"{"alg":"HS256","typ":"JWT"}"#);
        format!("{header}.{}.{}", part(payload), &MIXED[..43])
    }

    /// Variable, value and the id of the rule that must match, for every kind of key that can
    /// have a fake.
    #[allow(clippy::too_many_lines)] // one entry for every rule with a host
    fn keys() -> Vec<(&'static str, String, &'static str)> {
        let key = |prefix: &str, length: usize| format!("{prefix}{}", &MIXED.repeat(3)[..length]);
        let hex = |prefix: &str, length: usize| format!("{prefix}{}", &HEX[..length]);
        let service = r#"{"iss":"supabase","ref":"abcdefghij","role":"service_role"}"#;
        vec![
            ("A", key("sk_live_", 24), "stripe-live-secret"),
            ("A", key("sk_test_", 24), "stripe-test-secret"),
            ("A", key("rk_live_", 24), "stripe-live-restricted"),
            ("A", key("rk_test_", 24), "stripe-test-restricted"),
            ("A", key("ghp_", 36), "github-classic-token"),
            ("A", key("gho_", 36), "github-oauth-token"),
            ("A", key("ghu_", 36), "github-user-token"),
            ("A", key("ghs_", 36), "github-app-token"),
            ("A", key("ghr_", 36), "github-refresh-token"),
            (
                "A",
                format!("{}_{MIXED}", key("github_pat_", 22))[..93].to_owned(),
                "github-fine-grained-token",
            ),
            ("A", key("glpat-", 20), "gitlab-token"),
            ("A", key("glpat-", 27) + ".01.0a1b2c3d4", "gitlab-token"),
            (
                "A",
                key(&format!("xox{}", "b-123456789012-123456789012-"), 24),
                "slack-token",
            ),
            (
                "A",
                key("https://hooks.slack.com/services/T0A1B2C3D/B0A1B2C3D/", 24),
                "slack-webhook",
            ),
            ("A", key("sk-ant-api03-", 60), "anthropic-api-key"),
            ("A", key("sk-proj-", 48), "openai-api-key"),
            ("A", key("sk-", 48), "openai-api-key"),
            ("A", key("AIza", 35), "google-api-key"),
            ("TWILIO_AUTH_TOKEN", hex("", 32), "twilio-auth-token"),
            (
                "A",
                format!("{}.{}", key("SG.", 22), &MIXED[..43]),
                "sendgrid-api-key",
            ),
            (
                "A",
                format!("{}_{}", key("re_", 8), &MIXED[..24]),
                "resend-api-key",
            ),
            ("A", hex("key-", 32), "mailgun-api-key"),
            (
                "A",
                format!("{}-{}-{}", &HEX[..32], &HEX[..8], &HEX[8..16]),
                "mailgun-api-key",
            ),
            ("A", key("npm_", 36), "npm-token"),
            ("A", key("pypi-AgEIcHlwaS5vcmc", 60), "pypi-token"),
            ("A", jwt(service), "supabase-service-role-key"),
            ("A", key("sb_secret_", 31), "supabase-secret-key"),
            ("VERCEL_TOKEN", key("", 24), "vercel-token"),
            ("CLOUDFLARE_API_TOKEN", key("", 40), "cloudflare-api-token"),
            (
                "CLOUDFLARE_API_KEY",
                hex("", 37),
                "cloudflare-global-api-key",
            ),
            ("A", hex("dop_v1_", 64), "digitalocean-token"),
            ("A", hex("shpat_", 32), "shopify-token"),
            (
                "A",
                format!("M{}.{}.{}", &MIXED[..23], &MIXED[..6], &MIXED[..27]),
                "discord-bot-token",
            ),
            ("A", key("123456789:AA", 33), "telegram-bot-token"),
            ("A", key("sk_org_live_", 24), "stripe-live-org-key"),
            ("A", key("sk_org_test_", 24), "stripe-test-org-key"),
            (
                "CLERK_SECRET_KEY",
                key("sk_live_", 40),
                "clerk-live-secret-key",
            ),
            (
                "CLERK_SECRET_KEY",
                key("sk_test_", 40),
                "clerk-test-secret-key",
            ),
            ("A", key("gldt-", 20), "gitlab-automation-token"),
            ("A", key("glft-", 20), "gitlab-limited-token"),
            ("A", key("ABSK", 128), "aws-bedrock-api-key"),
            (
                "A",
                key(&format!("xapp-{}", "1-A0123BCDEF-1234567890123-"), 64),
                "slack-app-token",
            ),
            ("A", key("sk-ant-oat01-", 60), "anthropic-oauth-token"),
            ("A", hex("sk-or-v1-", 64), "openrouter-api-key"),
            ("A", key("gsk_", 52), "groq-api-key"),
            ("A", key("xai-", 80), "xai-api-key"),
            ("A", key("pplx-", 48), "perplexity-api-key"),
            ("A", key("r8_", 37), "replicate-api-token"),
            ("A", key("hf_", 34), "huggingface-token"),
            ("A", hex("sk_", 48), "elevenlabs-api-key"),
            (
                "A",
                format!("{}_{}", hex("lsv2_pt_", 32), &HEX[..10]),
                "langsmith-api-key",
            ),
            (
                "A",
                format!("{}-{}", hex("sk-lf-", 8), "0a1b-4c5d-8e9f-0a1b2c3d4e5f"),
                "langfuse-secret-key",
            ),
            (
                "A",
                format!("{}_{}", key("pcsk_", 6), key("", 63)),
                "pinecone-api-key",
            ),
            ("A", key("AQ.Ab8", 44), "google-auth-key"),
            ("A", key("GOCSPX-", 28), "google-oauth-client-secret"),
            ("A", key("ya29.", 60), "google-oauth-access-token"),
            ("A", key("1//0", 99), "google-oauth-refresh-token"),
            (
                "A",
                format!("{}-{}", hex("xkeysib-", 64), &MIXED[..16]),
                "brevo-api-key",
            ),
            ("A", key("dckr_pat_", 27), "docker-token"),
            ("A", hex("sbp_", 40), "supabase-access-token"),
            ("A", key("vcp_", 56), "vercel-prefixed-token"),
            ("A", key("vck_", 56), "vercel-ai-gateway-key"),
            (
                "A",
                format!("{}{}", key("cfut_", 40), &HEX[..8]),
                "cloudflare-scannable-token",
            ),
            (
                "A",
                format!("{}{}", key("cfk_", 40), &HEX[..8]),
                "cloudflare-scannable-global-key",
            ),
            ("A", key("nfp_", 36), "netlify-token"),
            ("A", key("fm2_", 120), "fly-token"),
            ("A", key("HRKU-", 60), "heroku-api-key"),
            ("A", key("dp.pt.", 43), "doppler-token"),
            ("A", hex("pul-", 40), "pulumi-token"),
            (
                "A",
                format!("{}.atlasv1.{}", key("", 14), key("", 67)),
                "terraform-cloud-token",
            ),
            ("A", hex("dapi", 32), "databricks-token"),
            (
                "A",
                format!("{}CNTRL-{}", key("tskey-api-k", 10), key("", 32)),
                "tailscale-key",
            ),
            ("A", key("sq0atp-", 22), "square-token"),
            (
                "SQUARE_ACCESS_TOKEN",
                key("EAAA", 60),
                "square-access-token",
            ),
            (
                "A",
                format!("{}_{}_aB3", hex("pdl_live_apikey_", 26), key("", 22)),
                "paddle-live-api-key",
            ),
            (
                "A",
                format!("{}_{}_aB3", hex("pdl_sdbx_apikey_", 26), key("", 22)),
                "paddle-sandbox-api-key",
            ),
            ("A", key("polar_oat_", 43), "polar-token"),
            (
                "A",
                key("https://discord.com/api/webhooks/123456789012345678/", 68),
                "discord-webhook",
            ),
            ("A", key("lin_api_", 40), "linear-api-key"),
            ("A", key("ntn_12345678901", 35), "notion-token"),
            ("A", key("secret_", 43), "notion-legacy-token"),
            ("A", format!("{}.{HEX}", key("pat", 14)), "airtable-token"),
            ("A", key("figd_", 40), "figma-token"),
            ("A", key("ATATT3", 60), "atlassian-api-token"),
            (
                "A",
                format!("{}-{}", hex("PMAK-", 24), &HEX[..34]),
                "postman-api-key",
            ),
            (
                "A",
                format!("{}_{}", key("sntrys_eyJ", 40), &MIXED[..43]),
                "sentry-org-token",
            ),
            ("A", hex("sntryu_", 64), "sentry-user-token"),
            ("A", key("phx_", 43), "posthog-personal-api-key"),
            ("A", key("phs_", 43), "posthog-secret-key"),
            ("A", key("NRAK-", 27), "newrelic-user-key"),
            (
                "A",
                format!("{}_{}", key("glsa_", 32), &HEX[..8]),
                "grafana-service-account-token",
            ),
            ("A", key("glc_eyJ", 60), "grafana-cloud-token"),
            ("A", key("napi_", 64), "neon-api-key"),
            ("A", key("pscale_tkn_", 43), "planetscale-token"),
        ]
    }

    fn project(name: &str) -> Option<String> {
        let address = match name {
            "SUPABASE_URL" => "https://klmnopqrst.supabase.co/",
            "SHOPIFY_STORE_DOMAIN" => "one.myshopify.com",
            "PINECONE_INDEX_HOST" => "index-a1b2.svc.aped-4627-b74a.pinecone.io",
            "DATABRICKS_HOST" => "https://dbc-a1b2c3d4-e5f6.cloud.databricks.com",
            "JIRA_URL" => "https://one.atlassian.net",
            "GRAFANA_URL" => "https://one.grafana.net",
            _ => return None,
        };
        Some(address.to_owned())
    }

    #[test]
    fn covers_every_key_that_can_be_swapped() {
        let covered: HashSet<&str> = keys().iter().map(|(_, _, rule)| *rule).collect();
        for rule in &rules().rules {
            let swappable = !rule.hosts.is_empty() || !rule.host_vars.is_empty();
            assert_eq!(covered.contains(rule.id.as_str()), swappable, "{}", rule.id);
        }
    }

    #[test]
    fn fakes_look_like_the_real_key() {
        for (name, real, id) in keys() {
            let Plan::Fake(secret) = plan(name, &real, &project) else {
                panic!("{id} has no fake");
            };
            let fake = secret.fake.as_str();
            assert_ne!(fake, real);
            assert_eq!(fake.len(), real.len(), "{id}");
            assert!(is_fake(fake), "{id}: {fake}");
            assert!(!is_fake(&real), "{id}");
            let found = rules().find_named(name, fake);
            assert!(
                found.iter().any(|found| found.rule.id == id),
                "{id}: {fake}"
            );
            for (real, fake) in real.bytes().zip(fake.bytes()) {
                let same_kind = real.is_ascii_alphanumeric() == fake.is_ascii_alphanumeric();
                assert!(
                    same_kind && (real == fake || real.is_ascii_alphanumeric()),
                    "{id}"
                );
            }
            assert!(secret.hosts.len() + secret.asked_hosts.len() > 0, "{id}");
            for host in &secret.hosts {
                assert!(crate::hosts::HostPattern::parse(host).is_some(), "{host}");
            }
        }
    }

    #[test]
    fn fakes_share_nothing_but_their_shape() {
        let real = format!("sk_live_{}", &MIXED[..24]);
        let rule = rules().rule("stripe-live-secret");
        let fakes: HashSet<String> = (0..50).map(|_| fake_for(rule, &real).unwrap()).collect();
        assert_eq!(fakes.len(), 50);
        for fake in &fakes {
            let kept = real.bytes().zip(fake.bytes()).skip(8);
            let same = kept.filter(|(real, fake)| real == fake).count();
            assert!(same < 12, "{same} of 24 characters are the same");
        }
    }

    #[test]
    fn a_changed_fake_is_not_a_fake() {
        let fake = fake_for(None, MIXED).unwrap();
        assert!(is_fake(&fake));
        assert!(!is_fake(&fake[1..]));
        assert!(!is_fake(&format!("{fake}a")));
        assert!(!is_fake(""));
        assert!(!is_fake("short"));
    }

    #[test]
    fn keeps_punctuation_in_custom_secrets() {
        let real = "pässword/with+signs==and-0123456789-digits";
        let fake = fake_for(None, real).unwrap();
        assert_eq!(fake.len(), real.len());
        assert!(fake.contains('ä') && fake.contains("=="));
        assert!(is_fake(&fake));
        assert_eq!(fake_for(None, "too-short-1"), None);
        assert_eq!(fake_for(None, "----------------------"), None);
    }

    #[test]
    fn says_why_a_variable_keeps_its_value() {
        let why = |name: &str, value: &str| match plan(name, value, &|_| None) {
            Plan::Fake(secret) => panic!("{name} got a fake for {:?}", secret.hosts),
            Plan::Keep(why) => why,
        };
        let aws = format!("AKIA{}", "Z".repeat(16));
        assert_eq!(why("AWS_ACCESS_KEY_ID", &aws), Unfaked::Signing);
        let webhook = format!("whsec_{}", &MIXED[..32]);
        assert_eq!(why("STRIPE_WEBHOOK_SECRET", &webhook), Unfaked::Signing);
        let url = "postgres://app:password@db.example.test:5432/app";
        assert_eq!(why("DATABASE_URL", url), Unfaked::Connection);
        let publishable = format!("pk_live_{}", &MIXED[..24]);
        assert_eq!(why("STRIPE_KEY", &publishable), Unfaked::Public);
        let sid = format!("SK{}", &HEX[..32]);
        assert_eq!(why("TWILIO_API_KEY", &sid), Unfaked::Identifier);
        assert_eq!(why("SESSION_SECRET", MIXED), Unfaked::UnknownHost);
        let wrapped = format!("{{\"key\":\"sk_live_{}\"}}", &MIXED[..24]);
        assert_eq!(why("CONFIG", &wrapped), Unfaked::UnknownHost);
    }

    fn fake(value: &str, var: &dyn Fn(&str) -> Option<String>) -> FakeSecret {
        match plan("KEY", value, var) {
            Plan::Fake(secret) => secret,
            Plan::Keep(why) => panic!("{}", why.explain()),
        }
    }

    #[test]
    fn a_key_that_names_its_project_ignores_the_variables() {
        let service = r#"{"iss":"supabase","ref":"abcdefghij","role":"service_role"}"#;
        let secret = fake(&jwt(service), &project);
        assert_eq!(secret.hosts, ["abcdefghij.supabase.co"]);
        assert_eq!(secret.asked_hosts.len(), 0);
    }

    #[test]
    fn a_host_from_a_variable_has_to_be_approved() {
        let old = r#"{"iss":"supabase","role":"service_role"}"#;
        let new = format!("sb_secret_{}", &MIXED[..31]);
        for value in [jwt(old), new] {
            let mut secret = fake(&value, &project);
            assert_eq!(secret.hosts.len(), 0);
            let asked = secret.asked_hosts[0].to_string();
            assert_eq!(asked, "klmnopqrst.supabase.co (from SUPABASE_URL)");

            // Approved for another project, before someone changed the variable.
            assert!(!secret.approve("abcdefghij.supabase.co"));
            assert_eq!(secret.hosts.len(), 0);

            assert!(secret.approve("klmnopqrst.supabase.co"));
            assert_eq!(secret.hosts, ["klmnopqrst.supabase.co"]);
            assert_eq!(secret.asked_hosts.len(), 0);
        }
        let shop = fake(&format!("shpat_{}", &HEX[..32]), &project);
        assert_eq!(shop.hosts.len(), 0);
        assert_eq!(shop.asked_hosts[0].host, "one.myshopify.com");
    }

    #[test]
    fn a_key_stays_fake_when_the_variable_with_its_host_is_no_help() {
        let value = format!("sb_secret_{}", &MIXED[..31]);
        for url in [None, Some(""), Some("http://klmnopqrst.supabase.co")] {
            let secret = fake(&value, &|_| url.map(str::to_owned));
            assert_eq!(secret.hosts.len(), 0, "{url:?}");
            assert_eq!(secret.asked_hosts.len(), 0, "{url:?}");
        }
        // Supabase on this machine.
        let secret = fake(&value, &|_| Some("http://127.0.0.1:54321".to_owned()));
        assert_eq!(secret.hosts.len(), 0);
        assert_eq!(secret.asked_hosts.len(), 1);
        assert_eq!(secret.asked_hosts[0].host, "http://127.0.0.1:54321");
    }
}
