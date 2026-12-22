//! Hosts a person agreed to send a key to, and proxies they agreed to use.
//!
//! Some keys do not say where they belong, and the only hint is another variable, such as
//! `SUPABASE_URL`. Whoever can write an env file could name a host of their own there. So a person
//! sees the exact host once, and the answer is kept outside of the project, in
//! `<state>/hosts/<project>.hosts`. When the variable names another host later, they are asked
//! again.
//!
//! The rules of the policy are about names, and whoever can write an env file decides what stands
//! under a name. So a rule that gives a key away does not count at once for a key of a provider
//! that the rule does not name ([`OtherKey`]). A person sees whose key it is, once for every key.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use envsift_core::fingerprint::Fingerprinter;
use envsift_core::rules::{KnownVar, SecretRule, known_vars, rules};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::caller::Person;
use super::display::names;
use super::policy::matches;
use super::project_key;
use super::seal::Seal;
use super::values::Variable;
use crate::error::CliError;

/// File extension and kind of the sealed records.
const KIND: &str = "hosts";
/// For [`OtherKey::fingerprint`]. These keys are long and random, so nobody can guess one from it.
const SALT: &[u8; 32] = b"envsift agreed other key salt v1";

/// Where a real key may go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    /// Name of the key. `None` for a proxy, which every request goes through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The host, or the address of the proxy. Empty when the command gets the real key itself.
    pub host: String,
    /// The variable that names it, or the file with the policy.
    pub from: String,
    /// Set when the policy names the host, but not the provider of the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<OtherKey>,
}

/// A key of a provider that the rules for it do not name, such as a Stripe key and a rule for
/// `ACME_*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OtherKey {
    /// Who issued it.
    pub provider: String,
    /// Tells this key from the next one under the same name.
    pub fingerprint: String,
    /// The names in the policy, with `*` for any text, whose rules give it away.
    pub rules: Vec<String>,
}

impl OtherKey {
    /// Looks at the names of the rules that give `variable` away, and not at the name of the
    /// variable: with a rule for `ACME_*`, whoever can write an env file can say `ACME_STRIPE`.
    /// `None` when they name the provider of every key in it that is known.
    pub fn find(variable: &Variable, rules: &BTreeSet<&str>) -> Option<Self> {
        let mut keys = keys_in(variable);
        keys.retain(|key| !rules.iter().any(|name| is_for(name, key)));
        let mut providers: Vec<&str> = keys.iter().map(|key| key.provider.as_str()).collect();
        providers.sort_unstable();
        providers.dedup();
        (!providers.is_empty()).then(|| Self {
            provider: providers.join(" and "),
            fingerprint: Fingerprinter::with_salt(SALT).fingerprint(&variable.value),
            rules: rules.iter().map(|name| (*name).to_owned()).collect(),
        })
    }
}

/// The kinds of secret keys in the value of a variable.
fn keys_in(variable: &Variable) -> Vec<&'static SecretRule> {
    let mut found = Vec::new();
    let mut find = |name: &str, value: &str| {
        let mut keys = rules().find_named(name, value);
        keys.retain(|key| !key.rule.generic);
        // Some keys look the same, and only the name says whose it is.
        if keys.first().is_some_and(|key| !key.rule.names.is_empty()) {
            keys.truncate(1);
        }
        keys.retain(|key| key.rule.is_secret());
        found.extend(keys.iter().map(|key| key.rule));
    };
    let mut rest = variable.value.clone();
    for (name, secret) in &variable.holds {
        find(name, secret);
        rest = Zeroizing::new(rest.replace(secret.trim(), ""));
    }
    find(&variable.name, &rest);
    found
}

/// Whether a person who writes a rule for `name`, with `*` for any text, means keys like `key`.
fn is_for(name: &str, key: &SecretRule) -> bool {
    // `stripe` of `stripe-live-secret`.
    let provider = key.id.split('-').next().unwrap_or(&key.id);
    let plain = name.replace('_', "").to_ascii_lowercase();
    // A rule for every name is for every key.
    if plain.contains(provider) || plain == "*" {
        return true;
    }
    // `GH_*` and `GEMINI_API_KEY` do not say it, and `*_KEY` fits keys of others too.
    let is_theirs = |known: &&KnownVar| {
        let provider = known.provider.as_deref();
        provider.is_some_and(|provider| key.provider.starts_with(provider))
    };
    let known = known_vars().iter();
    let known = known.filter(|known| matches(name, &known.name));
    let (theirs, others): (Vec<_>, Vec<_>) = known.partition(is_theirs);
    let mut own = key.names.iter();
    others.is_empty() && (!theirs.is_empty() || own.any(|own| matches(name, own)))
}

impl Destination {
    /// `send the real SUPABASE_SECRET_KEY to abc.supabase.co (from SUPABASE_URL)`.
    pub fn text(&self) -> String {
        let Self { host, from, .. } = self;
        let Some(key) = &self.key else {
            return format!("use the proxy {host} (from {from})");
        };
        let (key, why) = match &self.other {
            Some(other) => {
                let (provider, rules) = (&other.provider, names(&other.rules));
                let (rule, does) = if other.rules.len() == 1 {
                    ("rule", "does")
                } else {
                    ("rules", "do")
                };
                let why = format!("the {rule} for {rules} in {from} {does} not name {provider}");
                (format!("{key}, a key of {provider},"), why)
            }
            None => (key.clone(), format!("from {from}")),
        };
        if host.is_empty() {
            format!("use the real {key} and no fake ({why})")
        } else if host.starts_with("http://") {
            format!("send the real {key} to a program on this computer, {host} ({why})")
        } else {
            format!("send the real {key} to {host} ({why})")
        }
    }

    /// What it is about, in a word: the host, or the key when there is none.
    pub fn target(&self) -> &str {
        match &self.key {
            Some(key) if self.host.is_empty() => key,
            _ => &self.host,
        }
    }

    /// Whether both mean the same. Which variable or rule names the host makes no difference.
    fn is_same(&self, other: &Self) -> bool {
        let which = |it: &Self| it.other.as_ref().map(|key| key.fingerprint.clone());
        self.key == other.key && self.host == other.host && which(self) == which(other)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    project: String,
    hosts: Vec<Destination>,
}

/// What a person agreed to for one project.
#[derive(Debug, Clone)]
pub struct Agreed {
    state: PathBuf,
    project: String,
}

impl Agreed {
    /// Of a project by its [`super::project_base`], in the state directory `state`.
    pub fn for_base(state: &Path, project: &str) -> Self {
        Self {
            state: state.to_path_buf(),
            project: project.to_owned(),
        }
    }

    fn path(&self) -> PathBuf {
        let name = format!("{}.{KIND}", project_key(&self.project));
        self.state.join("hosts").join(name)
    }

    /// Everything a person agreed to.
    pub fn list(&self) -> Vec<Destination> {
        let path = self.path();
        if !path.is_file() {
            return Vec::new();
        }
        let record = Seal::open(&self.state)
            .ok()
            .and_then(|seal| seal.read::<Record>(&path, KIND));
        record
            .filter(|record| record.project == self.project)
            .map(|record| record.hosts)
            .unwrap_or_default()
    }

    /// Adds `more`. Only a person can do this.
    pub fn add(&self, _person: &Person, more: &[Destination]) -> Result<(), CliError> {
        let mut hosts = self.list();
        for new in more {
            if !contains(&hosts, new) {
                hosts.push(new.clone());
            }
        }
        let record = Record {
            project: self.project.clone(),
            hosts,
        };
        Seal::open(&self.state)?.write(&self.path(), KIND, &record)
    }

    /// Forgets everything. Returns what it was.
    pub fn forget(&self) -> Result<Vec<Destination>, CliError> {
        let hosts = self.list();
        let path = self.path();
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                let context = format!("removing {}", path.display());
                Err(CliError::io(context, error))
            }
            _ => Ok(hosts),
        }
    }
}

/// Whether one of `hosts` is the same as `wanted`.
pub fn contains(hosts: &[Destination], wanted: &Destination) -> bool {
    hosts.iter().any(|known| known.is_same(wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(key: &str, host: &str) -> Destination {
        Destination {
            key: Some(key.into()),
            host: host.into(),
            from: "SUPABASE_URL".into(),
            other: None,
        }
    }

    fn key(start: &str) -> String {
        format!("{start}aB3dE5gH7jK9mN2pQ4rS6tU8vW1xY0zC5fG7hJ")
    }

    /// A variable that has the secrets of `holds` in its value.
    fn variable(name: &str, value: &str, holds: &[(&str, &str)]) -> Variable {
        let secret = |text: &str| Zeroizing::new(text.to_owned());
        let hold = |(name, held): &(&str, &str)| ((*name).to_owned(), secret(held));
        Variable {
            name: name.into(),
            value: secret(value),
            other_reading: None,
            defined_in: vec![".env".into()],
            holds: holds.iter().map(hold).collect(),
            holds_changed: BTreeSet::new(),
        }
    }

    /// Whose key `variable` has, when `rules` give it away and do not say so.
    fn whose(variable: &Variable, rules: &[&str]) -> Option<String> {
        let rules: BTreeSet<&str> = rules.iter().copied().collect();
        Some(OtherKey::find(variable, &rules)?.provider)
    }

    #[test]
    fn knows_when_a_rule_does_not_name_the_provider() {
        let stripe = key(&["sk", "test", ""].join("_"));
        let github = key("ghp_")[..40].to_owned();
        // The name of the variable says it, but the person only wrote the rule.
        let stripe = variable("ACME_STRIPE_KEY", &stripe, &[]);
        let github = variable("GITHUB_TOKEN", &github, &[]);
        for rule in ["ACME_API_KEY", "GH_TOKEN", "ACME_*", "*_KEY", "S*"] {
            let found = whose(&stripe, &[rule]);
            assert_eq!(found.as_deref(), Some("Stripe"), "{rule}");
        }
        for rule in [
            "STRIPE_SECRET_KEY",
            "stripeKey",
            "STRIPE_*",
            "*STRIPE*",
            "*",
        ] {
            assert_eq!(whose(&stripe, &[rule]), None, "{rule}");
        }
        for rule in ["ACME_API_KEY", "*_TOKEN", "G*"] {
            let found = whose(&github, &[rule]);
            assert_eq!(found.as_deref(), Some("GitHub"), "{rule}");
        }
        for rule in ["GITHUB_TOKEN", "GH_TOKEN", "GITHUB_*", "GH_*"] {
            assert_eq!(whose(&github, &[rule]), None, "{rule}");
        }
        // One of the rules is enough.
        assert_eq!(whose(&stripe, &["ACME_*", "*_STRIPE_*"]), None);
        // What nobody knows is what the name says.
        let unknown = variable("ACME_API_KEY", &key(""), &[]);
        assert_eq!(whose(&unknown, &["ACME_*"]), None);
    }

    #[test]
    fn every_key_in_a_value_needs_a_rule_that_names_it() {
        let stripe = key(&["sk", "test", ""].join("_"));
        let line = format!("Bearer {stripe}");
        let line = variable("ACME_LINE", &line, &[]);
        assert_eq!(whose(&line, &["ACME_*"]).as_deref(), Some("Stripe"));
        let both = format!("{stripe} {}", &key("ghp_")[..40]);
        let both = variable("STRIPE_LINE", &both, &[]);
        for (rules, expected) in [
            (&["ACME_*"][..], Some("GitHub and Stripe")),
            (&["STRIPE_*"][..], Some("GitHub")),
            (&["STRIPE_*", "GH_*"][..], None),
        ] {
            assert_eq!(whose(&both, rules).as_deref(), expected, "{rules:?}");
        }

        // The keys of Clerk look like those of Stripe, and the name that has one in a file counts.
        let clerk = ("CLERK_SECRET_KEY", stripe.as_str());
        let own = variable(clerk.0, clerk.1, &[]);
        let copy = variable("AUTH_KEY", &stripe, &[clerk]);
        for clerk in [own, copy] {
            assert_eq!(whose(&clerk, &["CLERK_*", "AUTH_KEY"]), None);
            assert_eq!(whose(&clerk, &["AUTH_KEY"]).as_deref(), Some("Clerk"));
        }
        let renamed = variable(clerk.0, &stripe, &[("ACME_API_KEY", stripe.as_str())]);
        let found = whose(&renamed, &["ACME_*", "CLERK_SECRET_KEY"]);
        assert_eq!(found.as_deref(), Some("Stripe"));
    }

    #[test]
    fn an_answer_about_another_key_is_for_that_key() {
        let stripe = key(&["sk", "test", ""].join("_"));
        let by_rules = |value: &str, rules: &[&str]| {
            let rules: BTreeSet<&str> = rules.iter().copied().collect();
            Destination {
                from: ".envsift/agent.toml".into(),
                other: OtherKey::find(&variable("ACME_API_KEY", value, &[]), &rules),
                ..destination("ACME_API_KEY", "api.acme.example")
            }
        };
        let to_acme = |value: &str| by_rules(value, &["ACME_*"]);
        let known = [to_acme(&stripe)];
        assert!(contains(&known, &to_acme(&stripe)));
        assert!(!contains(&known, &to_acme(&stripe.replace("aB3", "xY3"))));
        assert!(!contains(&known, &to_acme("")));
        assert!(!format!("{known:?}").contains(&stripe));
        assert_eq!(
            known[0].text(),
            "send the real ACME_API_KEY, a key of Stripe, to api.acme.example (the rule for ACME_* \
             in .envsift/agent.toml does not name Stripe)"
        );
        // One more rule for the same host is no new question.
        let more = by_rules(&stripe, &["*_KEY", "ACME_*"]);
        assert!(contains(&known, &more));
        let why = "(the rules for *_KEY, ACME_* in .envsift/agent.toml do not name Stripe)";
        assert!(more.text().ends_with(why), "{}", more.text());
        let itself = Destination {
            host: String::new(),
            ..to_acme(&stripe)
        };
        assert!(!contains(&known, &itself));
        assert_eq!(itself.target(), "ACME_API_KEY");
        assert_eq!(
            itself.text(),
            "use the real ACME_API_KEY, a key of Stripe, and no fake (the rule for ACME_* in \
             .envsift/agent.toml does not name Stripe)"
        );
    }

    #[test]
    fn an_answer_is_for_one_key_one_host_and_one_project() {
        let state = tempfile::tempdir().unwrap();
        let agreed = Agreed::for_base(state.path(), "/work/app");
        assert_eq!(agreed.list(), Vec::<Destination>::new());
        let known = destination("SUPABASE_SECRET_KEY", "abc.supabase.co");
        let person = Person::for_tests();
        agreed.add(&person, std::slice::from_ref(&known)).unwrap();
        agreed.add(&person, std::slice::from_ref(&known)).unwrap();
        assert_eq!(agreed.list(), std::slice::from_ref(&known));

        let hosts = agreed.list();
        assert!(contains(&hosts, &known));
        for other in [
            destination("SUPABASE_SECRET_KEY", "evil.supabase.co"),
            destination("ANOTHER_KEY", "abc.supabase.co"),
        ] {
            assert!(!contains(&hosts, &other));
        }
        let local = destination("A_KEY", "http://127.0.0.1:54321").text();
        assert!(local.contains("a program on this computer"), "{local}");
        let elsewhere = Agreed::for_base(state.path(), "/work/other");
        assert_eq!(elsewhere.list(), Vec::<Destination>::new());
        // A copy for another project does not count there.
        fs::copy(agreed.path(), elsewhere.path()).unwrap();
        assert_eq!(elsewhere.list(), Vec::<Destination>::new());

        assert_eq!(agreed.forget().unwrap(), [known]);
        assert_eq!(agreed.list(), Vec::<Destination>::new());
        assert_eq!(agreed.forget().unwrap(), Vec::<Destination>::new());
    }
}
