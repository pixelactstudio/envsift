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
//! that the name does not fit ([`OtherKey`]). A person sees whose key it is, once for every key.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use envsift_core::fingerprint::Fingerprinter;
use envsift_core::rules::{known_var, rules};
use serde::{Deserialize, Serialize};

use super::caller::Person;
use super::project_key;
use super::seal::Seal;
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
    /// Set when the policy names the host, but the key is not one that the name stands for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<OtherKey>,
}

/// A key of a provider that the name of its variable does not fit, such as a Stripe key in
/// `ACME_API_KEY`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OtherKey {
    /// Who issued it.
    pub provider: String,
    /// Tells this key from the next one under the same name.
    pub fingerprint: String,
}

impl OtherKey {
    /// `None` when the value is no key that the rules know, or one that the name fits.
    pub fn find(name: &str, value: &str) -> Option<Self> {
        let rule = rules().provider_rule(name, value)?;
        // `stripe` of `stripe-live-secret`.
        let provider = rule.id.split('-').next().unwrap_or(&rule.id);
        let plain = name.replace('_', "").to_ascii_lowercase();
        // `GH_TOKEN` and `GEMINI_API_KEY` do not say it.
        let known = known_var(name).and_then(|known| known.provider.as_deref());
        let is_known = known.is_some_and(|known| rule.provider.starts_with(known));
        let fits = plain.contains(provider) || is_known || rule.names.iter().any(|it| it == name);
        (rule.is_secret() && !fits).then(|| Self {
            provider: rule.provider.clone(),
            fingerprint: Fingerprinter::with_salt(SALT).fingerprint(value),
        })
    }
}

impl Destination {
    /// `send the real SUPABASE_SECRET_KEY to abc.supabase.co (from SUPABASE_URL)`.
    pub fn text(&self) -> String {
        let Self { host, from, .. } = self;
        let key = self.key.as_ref().map(|key| match &self.other {
            Some(other) => format!("{key}, a key of {},", other.provider),
            None => key.clone(),
        });
        match key {
            Some(key) if host.is_empty() => format!("use the real {key} and no fake (from {from})"),
            Some(key) if host.starts_with("http://") => {
                format!("send the real {key} to a program on this computer, {host} (from {from})")
            }
            Some(key) => format!("send the real {key} to {host} (from {from})"),
            None => format!("use the proxy {host} (from {from})"),
        }
    }

    /// What it is about, in a word: the host, or the key when there is none.
    pub fn target(&self) -> &str {
        match &self.key {
            Some(key) if self.host.is_empty() => key,
            _ => &self.host,
        }
    }

    /// Whether both mean the same. Which variable names the host makes no difference.
    fn is_same(&self, other: &Self) -> bool {
        self.key == other.key && self.host == other.host && self.other == other.other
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

    #[test]
    fn knows_when_a_name_does_not_fit_the_key() {
        let stripe = key(&["sk", "test", ""].join("_"));
        let github = key("ghp_")[..40].to_owned();
        let whose = |name: &str, value: &str| Some(OtherKey::find(name, value)?.provider);
        for name in ["ACME_API_KEY", "PAYMENT_KEY", "GH_TOKEN"] {
            assert_eq!(whose(name, &stripe).as_deref(), Some("Stripe"), "{name}");
        }
        for name in ["STRIPE_SECRET_KEY", "SHOP_STRIPE_KEY", "stripeKey"] {
            assert_eq!(whose(name, &stripe), None, "{name}");
        }
        assert_eq!(whose("ACME_API_KEY", &github).as_deref(), Some("GitHub"));
        for name in ["GITHUB_TOKEN", "GH_TOKEN"] {
            assert_eq!(whose(name, &github), None, "{name}");
        }
        // A part of a longer value counts too, and what nobody knows does not.
        let line = format!("Bearer {stripe}");
        assert_eq!(whose("ACME_LINE", &line).as_deref(), Some("Stripe"));
        assert_eq!(whose("ACME_API_KEY", &key("")), None);
    }

    #[test]
    fn an_answer_about_another_key_is_for_that_key() {
        let stripe = key(&["sk", "test", ""].join("_"));
        let to_acme = |value: &str| Destination {
            other: OtherKey::find("ACME_API_KEY", value),
            ..destination("ACME_API_KEY", "api.acme.example")
        };
        let known = [to_acme(&stripe)];
        assert!(contains(&known, &to_acme(&stripe)));
        assert!(!contains(&known, &to_acme(&stripe.replace("aB3", "xY3"))));
        assert!(!contains(&known, &to_acme("")));
        assert!(!format!("{known:?}").contains(&stripe));
        assert_eq!(
            known[0].text(),
            "send the real ACME_API_KEY, a key of Stripe, to api.acme.example (from SUPABASE_URL)"
        );
        let itself = Destination {
            host: String::new(),
            ..to_acme(&stripe)
        };
        assert!(!contains(&known, &itself));
        assert_eq!(itself.target(), "ACME_API_KEY");
        assert_eq!(
            itself.text(),
            "use the real ACME_API_KEY, a key of Stripe, and no fake (from SUPABASE_URL)"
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
