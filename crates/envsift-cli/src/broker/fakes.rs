//! Fake keys for the commands that agents run.
//!
//! The command gets a fake for every key that EnvSift knows the host of. Its web requests go
//! through a proxy that only exists for this run ([`envsift_proxy`]) and puts the real key in,
//! for that host and nowhere else. What the command prints, uploads or writes down is a fake.
//!
//! Secrets that sign something or open a database cannot be faked. The command gets those as they
//! are, and [`Fakes::real`] names them.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use envsift_core::scrub::is_sensitive;
use envsift_proxy::{
    Action, AskedHost, CompanyProxy, Event, FakeSecret, Places, Plan, ProxyConfig, ProxyHandle,
    Reason, is_host_of, plan, start, without_tls,
};
use serde::Serialize;
use zeroize::Zeroizing;

use super::GUIDE;
use super::agreed::{Destination, OtherKey, contains};
use super::audit::KeyUse;
use super::caller::{BROKER_ENV, FAKE_KEYS};
use super::display::names;
use super::lock::Launch;
use super::policy::{Policy, Rule};
use super::process::Finished;
use super::values::Variable;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::failed;
use crate::share::team_env::Values;

/// Different things that are remembered about the requests of a run.
const MAX_USES: usize = 100;
/// Notes about requests after a run.
const MAX_NOTES: usize = 5;
/// Where the rules of a person are.
const POLICY: &str = ".envsift/agent.toml";

/// The fake keys of one run.
#[derive(Default)]
pub struct Fakes {
    /// Longest real key first, so that a key which is a part of another one comes later.
    secrets: Vec<FakeSecret>,
    /// Variables with a fake in them, see [`Variable::label`].
    names: Vec<String>,
    /// Secrets that the command gets as they are.
    pub real: Vec<String>,
    /// Hosts and proxies that nobody has agreed to yet.
    pub open: Vec<Destination>,
    company_proxy: Option<CompanyProxy>,
    running: Option<ProxyHandle>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

/// Requests with the same outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    keys: Vec<String>,
    host: String,
    action: Action,
    reason: Option<Reason>,
    requests: usize,
}

/// What became of the fakes of a run.
#[derive(Debug, Default)]
pub struct Report {
    /// For the log.
    pub uses: Vec<KeyUse>,
    /// What the agent and the person should know, one sentence each.
    pub notes: Vec<String>,
    /// The hosts and proxies that the command needed and nobody has agreed to.
    pub open: Vec<Destination>,
}

impl Fakes {
    /// Decides which variables get a fake. `agreed` is what a person agreed to earlier.
    pub fn plan(variables: &[Variable], policy: &Policy, agreed: &[Destination]) -> Self {
        let value_of = |name: &str| {
            let found = variables.iter().find(|variable| variable.name == name);
            found.map(|variable| variable.value.as_str().to_owned())
        };
        let mut fakes = Self::default();
        // The command never sees a key alone that a later line took the place of, but it can be in
        // the text of another variable.
        let holds = variables.iter().flat_map(|variable| {
            let all = &variable.holds;
            all.iter().map(move |(name, secret)| (name, secret, all))
        });
        for (name, secret, all) in holds {
            let mut known = fakes.secrets.iter();
            let is_known = known.any(|known| known.real.as_str() == secret.trim());
            // Another name may say less about the key.
            let mut own = variables.iter().filter(|variable| variable.name == *name);
            if !is_known && !own.any(|variable| variable.value == *secret) {
                fakes.add(&held(name, secret, all), policy, agreed, &value_of);
            }
        }
        let mut kept = Vec::new();
        // A copy comes after what it is a copy of, and gets the same fake.
        let mut variables: Vec<&Variable> = variables.iter().collect();
        variables.sort_by_key(|variable| variable.secrets_from().len());
        for variable in variables {
            let mut known = fakes.secrets.iter();
            if !variable.holds.is_empty() && known.any(|secret| secret.real == variable.value) {
                kept.push(variable);
                continue;
            }
            // Something is left of a key that the command must not have, but it is not that key.
            let mut known = fakes.secrets.iter();
            if known.any(|secret| variable.holds_changed.contains(&secret.name)) {
                if let Some(secret) = FakeSecret::new(&variable.name, &variable.value, Vec::new()) {
                    fakes.names.push(variable.label());
                    fakes.secrets.push(secret);
                    continue;
                }
            }
            if fakes.add(variable, policy, agreed, &value_of) {
                fakes.names.push(variable.label());
            } else {
                kept.push(variable);
            }
        }
        fakes
            .secrets
            .sort_by_key(|secret| std::cmp::Reverse(secret.real.len()));
        for variable in kept {
            let Variable { name, value, .. } = variable;
            // `Bearer <key>` is a fake by now.
            let given = Zeroizing::new(fakes.without_real(name, value));
            let has_fake = given != *value;
            let mut held = variable.holds.iter();
            let holds_others = !variable.secrets_from().is_empty();
            let is_real = if holds_others {
                !variable.holds_changed.is_empty()
                    || held.any(|(_, secret)| given.contains(secret.trim()))
            } else {
                is_sensitive(name, value) && !has_fake
            };
            if is_real {
                fakes.real.push(variable.label());
            } else if holds_others {
                fakes.names.push(variable.label());
            }
        }
        fakes.names.sort();
        fakes.real.sort();
        if !fakes.secrets.is_empty() {
            fakes.find_company_proxy(agreed);
        }
        fakes
    }

    /// Plans the fake for one variable. `false` when it cannot have one, or must not.
    fn add(
        &mut self,
        variable: &Variable,
        policy: &Policy,
        agreed: &[Destination],
        value_of: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        let rule = policy.rule_for(variable);
        let is_faked = policy.rule(&variable.name).is_faked();
        let (rule, waiting) = without_waiting(variable, rule, policy, agreed);
        let Some(mut secret) = fake_of(variable, &rule, is_faked, value_of) else {
            return false;
        };
        for asked in secret.asked_hosts.clone() {
            let destination = Destination {
                key: Some(variable.name.clone()),
                host: asked.host,
                from: asked.variable,
                other: None,
            };
            if contains(agreed, &destination) || rule.hosts.contains(&destination.host) {
                secret.approve(&destination.host);
            } else if !contains(&self.open, &destination) {
                self.open.push(destination);
            }
        }
        for destination in waiting {
            let host = &destination.host;
            let mut asked = secret.asked_hosts.iter();
            if secret.hosts.contains(host) || asked.any(|asked| asked.host == *host) {
                continue;
            }
            if !host.is_empty() {
                secret.asked_hosts.push(AskedHost {
                    host: host.clone(),
                    variable: destination.from.clone(),
                });
            }
            self.open.push(destination);
        }
        self.secrets.push(secret);
        true
    }

    /// The proxy that this network may need. The variable comes from whoever started envsift, so a
    /// person has to agree to the address.
    fn find_company_proxy(&mut self, agreed: &[Destination]) {
        if process_env(BROKER_ENV).is_some() {
            // It is the proxy of the run around this one.
            return;
        }
        let set = |spellings: [&'static str; 2]| {
            let mut found = spellings
                .into_iter()
                .filter_map(|name| Some((name, process_env(name)?)));
            found.find(|(_, value)| !value.is_empty())
        };
        let Some((from, address)) = set(["HTTPS_PROXY", "https_proxy"]) else {
            return;
        };
        let Some(mut proxy) = CompanyProxy::parse(&address) else {
            return;
        };
        let destination = Destination {
            key: None,
            host: proxy.to_string(),
            from: from.to_owned(),
            other: None,
        };
        if !contains(agreed, &destination) {
            self.open.push(destination);
            return;
        }
        proxy.no_proxy = set(["NO_PROXY", "no_proxy"]).map_or_else(String::new, |(_, list)| list);
        self.company_proxy = Some(proxy);
    }

    /// The variables with a fake in them, sorted.
    pub fn names(&self) -> Vec<String> {
        self.names.clone()
    }

    /// Starts the proxy, and puts the fakes into the environment of the command, which has the
    /// real values already.
    pub fn apply(&mut self, launch: &mut Launch, cache: PathBuf) -> Result<(), CliError> {
        launch.env(BROKER_ENV, FAKE_KEYS);
        if self.secrets.is_empty() {
            return Ok(());
        }
        // Everything that the command would get, because the shell of an agent can have a copy.
        for (name, value) in launch.variables() {
            let fake = self.without_real(&name, &value);
            if fake != value {
                launch.env(name, fake);
            }
        }
        let seen = Arc::clone(&self.seen);
        let config = ProxyConfig {
            secrets: self.secrets.clone(),
            company_proxy: self.company_proxy.take(),
            cache_dir: Some(cache),
            on_event: Some(Box::new(move |event| note(&seen, &event))),
            ..ProxyConfig::default()
        };
        let proxy = start(config)
            .map_err(|error| failed("fake_keys", format!("preparing fake keys: {error}")))?;
        let variables = launch.variables();
        for (name, value) in proxy.child_env(&|name| variables.get(name).cloned()) {
            launch.env(name, value);
        }
        self.running = Some(proxy);
        Ok(())
    }

    /// The value of a variable with every real key in it replaced.
    fn without_real(&self, name: &str, value: &str) -> String {
        let own = self
            .secrets
            .iter()
            .find(|secret| secret.name == name && *secret.real == value);
        if let Some(own) = own {
            return own.fake.clone();
        }
        self.secrets.iter().fold(value.to_owned(), |text, secret| {
            text.replace(secret.real.as_str(), &secret.fake)
        })
    }

    /// Stops the proxy and sums up what went through it.
    pub fn finish(self, finished: &Finished) -> Report {
        let Some(proxy) = self.running else {
            return Report::default();
        };
        proxy.stop();
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let is_refused = finished.exit_code != 0 && finished.looks_refused;
        report(&seen, self.open, is_refused)
    }
}

/// A secret that is only in the values of other variables, as a variable. `all` is what one of
/// those holds: the same secret can be there under more names, and the rules for all of them count.
fn held(name: &str, secret: &str, all: &Values) -> Variable {
    let mut holds = all.clone();
    holds.retain(|(other, same)| other != name && same.as_str() == secret);
    Variable {
        name: name.to_owned(),
        value: Zeroizing::new(secret.trim().to_owned()),
        other_reading: None,
        defined_in: Vec::new(),
        holds,
        holds_changed: BTreeSet::new(),
    }
}

/// The rule for a variable without what waits for a person, and what that is. A person wrote the
/// rule for some names, and did not see that one of them holds a key of another provider.
fn without_waiting(
    variable: &Variable,
    mut rule: Rule,
    policy: &Policy,
    agreed: &[Destination],
) -> (Rule, Vec<Destination>) {
    // With `COPY=${STRIPE_SECRET_KEY}` the rule for the second name counts too, and a person wrote
    // that one for this key.
    let mut names = variable.secrets_from();
    names.insert(&variable.name);
    let mut waiting = Vec::new();
    let mut is_agreed = |host: &str| {
        let rules = names.iter();
        let rules = rules.flat_map(|name| policy.rules_that_give(name, host));
        let rules: BTreeSet<&str> = rules.collect();
        let Some(other) = OtherKey::find(variable, &rules) else {
            return true;
        };
        let destination = Destination {
            key: Some(variable.name.clone()),
            host: host.to_owned(),
            from: POLICY.to_owned(),
            other: Some(other),
        };
        let is_agreed = contains(agreed, &destination);
        if !is_agreed {
            waiting.push(destination);
        }
        is_agreed
    };
    rule.real = rule.real && is_agreed("");
    rule.hosts.retain(|host| is_agreed(host));
    if !waiting.is_empty() && rule.hosts.is_empty() {
        // It says where the key goes at those hosts.
        rule.sent_in.clear();
    }
    (rule, waiting)
}

/// The fake for a variable. `None` when it cannot have one, or must not. `is_faked` says that the
/// policy named hosts for it, even when `rule` has none left. Then it stays fake everywhere.
fn fake_of(
    variable: &Variable,
    rule: &Rule,
    is_faked: bool,
    value_of: &dyn Fn(&str) -> Option<String>,
) -> Option<FakeSecret> {
    if rule.real {
        return None;
    }
    let (name, value) = (&variable.name, variable.value.as_str());
    let mut secret = match plan(name, value, value_of) {
        Plan::Fake(secret) => secret,
        Plan::Keep(_) if !is_faked => return None,
        Plan::Keep(_) => {
            // A person says where it goes. Without more words that is the usual header and not,
            // for example, the text of a message that other people can read.
            let mut secret = FakeSecret::new(name, value, Vec::new())?;
            secret.places = Places::from_rule(&[]);
            secret
        }
    };
    secret.hosts.extend(rule.hosts.iter().cloned());
    if !rule.sent_in.is_empty() {
        let places: Vec<String> = rule.sent_in.iter().cloned().collect();
        secret.places = Places::from_rule(&places);
    }
    Some(secret)
}

/// Remembers an event of the proxy.
fn note(seen: &Mutex<Vec<Seen>>, event: &Event) {
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    let same = seen.iter_mut().find(|seen| {
        seen.keys == event.keys
            && seen.host == event.host
            && seen.action == event.action
            && seen.reason == event.reason
    });
    if let Some(same) = same {
        same.requests += 1;
    } else if seen.len() < MAX_USES {
        seen.push(Seen {
            keys: event.keys.clone(),
            host: event.host.clone(),
            action: event.action,
            reason: event.reason,
            requests: 1,
        });
    }
}

/// `is_refused` says that the command failed and showed that a service did not take its key.
fn report(seen: &[Seen], mut open: Vec<Destination>, is_refused: bool) -> Report {
    let is_needed = |destination: &Destination| {
        seen.iter().any(|seen| match &destination.key {
            Some(key) => {
                let is_here = is_host_of(&destination.host, &seen.host) && seen.keys.contains(key);
                is_here && seen.reason == Some(Reason::NotApproved)
            }
            None => seen.reason == Some(Reason::Unreachable),
        })
    };
    // A policy with `fake = false` says that a fake does not work.
    open.retain(|destination| destination.host.is_empty() || is_needed(destination));

    let mut notes: Vec<String> = seen.iter().filter_map(explain).collect();
    if notes.len() > MAX_NOTES {
        let more = notes.len() - MAX_NOTES;
        notes.truncate(MAX_NOTES);
        notes.push(format!(
            "{more} more notes like these are in `envsift agent log --verbose`."
        ));
    }
    if is_refused && seen.is_empty() {
        notes.push(format!(
            "If a fake key was refused, the program went around EnvSift's proxy: \
             {GUIDE}#fake-keys"
        ));
    }
    Report {
        uses: seen.iter().map(Seen::for_log).collect(),
        notes,
        open,
    }
}

/// What to do about a request that did not work out. `None` when it did, or when a person is asked
/// about it anyway.
fn explain(seen: &Seen) -> Option<String> {
    let (host, reason) = (&seen.host, seen.reason?);
    if reason == Reason::NotApproved {
        return None;
    }
    if seen.action == Action::Refused {
        return Some(format!(
            "A request to {host} did not work: {}.",
            reason.explain()
        ));
    }
    let keys = names(&seen.keys);
    let why = format!("{keys} stayed fake at {host}: {}.", reason.explain());
    let remedy = match (reason, without_tls(host)) {
        (Reason::WrongHost, _) => "If it does, a person can add the host to `hosts`".to_owned(),
        (Reason::WrongPlace, _) => {
            "If this one does, a person can add the place to `sent_in`".to_owned()
        }
        (Reason::NotEncrypted, Some(plain)) => {
            format!("For a program on this computer, a person can write `{plain}` in `hosts`")
        }
        (Reason::NotEncrypted, None) => return Some(why + " Use its `https://` address."),
        _ => return Some(why),
    };
    Some(format!(
        "{why} {remedy} under `[variables.<NAME>]` in {POLICY}, and run `envsift agent trust`."
    ))
}

impl Seen {
    fn for_log(&self) -> KeyUse {
        KeyUse {
            keys: self.keys.clone(),
            host: self.host.clone(),
            action: code(self.action).unwrap_or_default(),
            reason: self.reason.and_then(code),
            requests: self.requests,
        }
    }
}

/// The name of an action or a reason in JSON.
fn code(value: impl Serialize) -> Option<String> {
    let value = serde_json::to_value(value).ok()?;
    value.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;
    use crate::broker::values::from_files;

    const MIXED: &str = "aB3dE5gH7jK9mN2pQ4rS6tU8vW1xY0zC";

    /// Projects that read env files in different ways: a file, and the package or text in it.
    const PROJECTS: &[(&str, &str)] = &[
        ("README.md", ""),
        ("package.json", "react"),
        ("package.json", "next"),
        ("package.json", "nuxt"),
        ("package.json", "expo"),
        ("package.json", "@sveltejs/kit"),
        ("package.json", "@types/bun"),
        ("package.json", "@nestjs/core"),
        ("package.json", "dotenv-expand"),
        ("composer.json", "laravel/framework"),
        ("composer.json", "symfony/framework-bundle"),
        ("Gemfile", "gem \"rails\"\ngem \"dotenv-rails\"\n"),
        ("requirements.txt", "flask\npython-dotenv\n"),
        ("go.mod", GO),
        ("wrangler.toml", "name = \"x\"\n"),
    ];
    const GO: &str = "module x\n\nrequire github.com/joho/godotenv v1.5.1\n";
    const COMPOSE: &str = "services:\n  web:\n    image: x\n    env_file: [.env, .env.local]\n";

    /// Ways to write down a reference to `KEY`.
    const REFERENCES: &[&str] = &[
        "KEY=zz${KEY}zz\n",
        "KEY=zz-$KEY\n",
        "A=zz${KEY}zz\nKEY=dummy\n",
        "KEY=dummy\nA=zz${KEY}zz\n",
        "B=${KEY}\nA=q${B}q\nB=x\nKEY=dummy\n",
        "A=zz${KEY}zz\n",
        "A=zz${NOPE:-${KEY}}zz\nB=${NOPE:-zz$KEY}\nC=${NOPE-${KEY}}\n",
        "A=${KEY}${KEY}\nB=${KEY}.${KEY}\n",
        "N=KEY\nA=${${N}}\nB=$${N}\nC=$$N\n",
        "NEXT_PUBLIC_A=${KEY}\nA=${KEY}\nPORT=${KEY}\nVITE_A=x${KEY}\n",
        "A=https://${KEY}@localhost:12111/\nB=http://localhost:12111/?k=${KEY}\n",
        "DATABASE_URL=postgres://u:${KEY}@localhost/x\n",
        "A=${KEY:0:20}\nB=${KEY#sk}\nC=${KEY%zz}\nD=${KEY/s/t}\n",
        "E=${KEY,,}\nF=${KEY^^}\nG=${#KEY}\nH=${!KEY}\n",
        "A=$(echo ${KEY})\nB=`echo $KEY`\n",
        "A='${KEY}'\nB=\"x ${KEY} \"\nC=\\${KEY}\nD=\"\\${KEY}\"\n",
    ];

    fn stripe_key() -> String {
        ["sk", "test", MIXED].join("_")
    }

    fn supabase_key() -> String {
        format!("sb_secret_{}", &MIXED[..31])
    }

    fn variables(pairs: &[(&str, &str)]) -> Vec<Variable> {
        let variable = |(name, value): &(&str, &str)| Variable {
            name: (*name).into(),
            value: Zeroizing::new((*value).into()),
            other_reading: None,
            defined_in: vec![".env".into()],
            holds: Vec::new(),
            holds_changed: BTreeSet::new(),
        };
        pairs.iter().map(variable).collect()
    }

    fn planned(pairs: &[(&str, &str)], policy: &str, agreed: &[Destination]) -> Fakes {
        let policy = Policy::parse(policy).unwrap();
        Fakes::plan(&variables(pairs), &policy, agreed)
    }

    fn places(names: &[&str]) -> Places {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        Places::from_rule(&names)
    }

    #[test]
    fn keys_with_a_known_host_get_a_fake_and_other_secrets_are_named() {
        let key = stripe_key();
        let line = format!("Bearer {key}");
        let pairs = [
            ("AUTH_LINE", line.as_str()),
            (
                "DATABASE_URL",
                "postgres://app:hunter2hunter2@db.example.com/app",
            ),
            ("PORT", "3000"),
            ("STRIPE_SECRET_KEY", key.as_str()),
        ];
        let fakes = planned(&pairs, "", &[]);
        assert_eq!(fakes.names(), ["STRIPE_SECRET_KEY"]);
        assert_eq!(fakes.real, ["DATABASE_URL"]);
        assert_eq!(fakes.open, Vec::<Destination>::new());

        let real = "[variables.\"STRIPE_*\"]\nfake = false\n";
        let fakes = planned(&pairs, real, &[]);
        assert_eq!(fakes.names(), Vec::<String>::new());
        assert_eq!(
            fakes.real,
            ["AUTH_LINE", "DATABASE_URL", "STRIPE_SECRET_KEY"]
        );
    }

    #[test]
    fn a_person_can_name_more_hosts_for_a_known_key() {
        let key = stripe_key();
        let hosts = "[variables.STRIPE_SECRET_KEY]\nhosts = [\"http://localhost:12111\"]\n";
        let fakes = planned(&[("STRIPE_SECRET_KEY", &key)], hosts, &[]);
        let Plan::Fake(known) = plan("STRIPE_SECRET_KEY", &key, &|_| None) else {
            panic!("the rules know Stripe");
        };
        let secret = &fakes.secrets[0];
        assert_ne!(known.hosts, Vec::<String>::new());
        assert_eq!(secret.hosts[..known.hosts.len()], known.hosts);
        assert_eq!(
            secret.hosts[known.hosts.len()..],
            ["http://localhost:12111"]
        );
        // Where Stripe takes its key does not change.
        assert_eq!(secret.places, known.places);
    }

    #[test]
    fn a_key_without_a_rule_only_goes_into_the_usual_header() {
        let pairs = [("ACME_API_KEY", MIXED)];
        assert_eq!(planned(&pairs, "", &[]).real, ["ACME_API_KEY"]);
        let hosts = "[variables.ACME_API_KEY]\nhosts = [\"api.acme.example\"]\n";
        let secret = &planned(&pairs, hosts, &[]).secrets[0];
        assert_eq!(secret.hosts, ["api.acme.example"]);
        assert_eq!(secret.places, places(&["header:authorization"]));
        let sent_in = format!("{hosts}sent_in = [\"header:x-api-key\", \"query:key\"]\n");
        let secret = &planned(&pairs, &sent_in, &[]).secrets[0];
        assert_eq!(secret.places, places(&["header:x-api-key", "query:key"]));
    }

    #[test]
    fn a_name_does_not_send_the_key_of_another_one_to_its_hosts() {
        let hosts = "[variables.ACME_API_KEY]\nhosts = [\"api.acme.example\"]\n";
        let policy = Policy::parse(hosts).unwrap();
        let key = stripe_key();
        let copy = |value: &str, from: &str| Variable {
            holds: vec![(from.into(), Zeroizing::new(value.into()))],
            ..variables(&[("ACME_API_KEY", value)]).remove(0)
        };
        // ACME_API_KEY=${STRIPE_SECRET_KEY}
        let mut all = variables(&[("STRIPE_SECRET_KEY", &key)]);
        all.insert(0, copy(&key, "STRIPE_SECRET_KEY"));
        let fakes = Fakes::plan(&all, &policy, &[]);
        let Plan::Fake(known) = plan("STRIPE_SECRET_KEY", &key, &|_| None) else {
            panic!("the rules know Stripe");
        };
        assert_eq!(fakes.secrets.len(), 1);
        assert_eq!(fakes.secrets[0].hosts, known.hosts);
        let names = ["ACME_API_KEY (from STRIPE_SECRET_KEY)", "STRIPE_SECRET_KEY"];
        assert_eq!(fakes.names(), names);

        // From the shell. The person named a host for it, so it does not become real either.
        let fakes = Fakes::plan(&[copy(MIXED, "OTHER_TOKEN")], &policy, &[]);
        assert_eq!(fakes.names(), ["ACME_API_KEY (from OTHER_TOKEN)"]);
        assert_eq!(fakes.secrets[0].hosts, Vec::<String>::new());
        assert_eq!(fakes.real, Vec::<String>::new());
    }

    #[test]
    fn no_reference_brings_a_key_into_a_command() {
        let key = stripe_key();
        let lower = key.to_lowercase();
        let parts = (12..=lower.len()).map(|end| &lower[end - 12..end]);
        let parts: Vec<&str> = parts.collect();
        for (project, compose) in PROJECTS.iter().flat_map(|it| [(it, false), (it, true)]) {
            let (file, text) = *project;
            let text = match file {
                "package.json" => format!(r#"{{"dependencies":{{"{text}":"1.0.0"}}}}"#),
                "composer.json" => format!(r#"{{"require":{{"{text}":"1.0.0"}}}}"#),
                _ => text.to_owned(),
            };
            for lines in REFERENCES {
                let lines = lines.replace("KEY", "STRIPE_SECRET_KEY");
                // In a file that wins, and below the key in the same file.
                for below in ["", lines.as_str()] {
                    let dir = tempfile::tempdir().unwrap();
                    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text);
                    write(file, &text).unwrap();
                    if compose {
                        write("compose.yaml", COMPOSE).unwrap();
                    }
                    write(".env", &format!("STRIPE_SECRET_KEY={key}\n{below}")).unwrap();
                    write(".env.local", &lines).unwrap();
                    write(".env.development", below).unwrap();

                    let loaded = from_files(dir.path(), "development").unwrap();
                    let fakes = Fakes::plan(&loaded.variables, &Policy::default(), &[]);
                    for Variable { name, value, .. } in &loaded.variables {
                        let given = fakes.without_real(name, value).to_lowercase();
                        let has_key = parts.iter().any(|part| given.contains(part));
                        assert!(!has_key, "{name}, {project:?}, {compose}: {lines}{below}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_key_that_another_line_replaces_gets_a_fake_too() {
        let key = stripe_key();
        let planned = |lines: &str, policy: &str| {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("go.mod"), GO).unwrap();
            let text = format!("STRIPE_SECRET_KEY={key}\n{lines}");
            fs::write(dir.path().join(".env"), text).unwrap();
            let loaded = from_files(dir.path(), "development").unwrap();
            Fakes::plan(&loaded.variables, &Policy::parse(policy).unwrap(), &[])
        };
        let Plan::Fake(known) = plan("STRIPE_SECRET_KEY", &key, &|_| None) else {
            panic!("the rules know Stripe");
        };
        let later = "A=zz${STRIPE_SECRET_KEY}zz\nSTRIPE_SECRET_KEY=x\n";
        let own = "STRIPE_SECRET_KEY=zz${STRIPE_SECRET_KEY}zz\n";
        let real = |name: &str| format!("[variables.{name}]\nfake = false\n");
        for (lines, policy, label) in [
            (later, String::new(), "A (from STRIPE_SECRET_KEY)"),
            // Whoever can write to the file chose this name.
            (later, real("A"), "A (from STRIPE_SECRET_KEY)"),
            (own, String::new(), "STRIPE_SECRET_KEY"),
        ] {
            let fakes = planned(lines, &policy);
            assert_eq!(fakes.names(), [label], "{policy}");
            assert_eq!(fakes.real, Vec::<String>::new(), "{policy}");
            let mut secrets = fakes.secrets.iter();
            let found = secrets.find(|secret| *secret.real == key).unwrap();
            assert_eq!(found.hosts, known.hosts, "{policy}");
        }
        // Only the name says what kind of key it is.
        let token = &MIXED[..24];
        let copy = format!("VERCEL_TOKEN={token}\nCOPY=${{VERCEL_TOKEN}}\nVERCEL_TOKEN=x\n");
        let fakes = planned(&copy, "");
        let names = ["COPY (from VERCEL_TOKEN)", "STRIPE_SECRET_KEY"];
        assert_eq!(fakes.names(), names);
        assert_eq!(fakes.real, Vec::<String>::new());
        // A person wants the real key, and the agent hears which text has it.
        let fakes = planned(later, &real("STRIPE_SECRET_KEY"));
        assert_eq!(fakes.real, ["A (from STRIPE_SECRET_KEY)"]);
        assert_eq!(fakes.names(), Vec::<String>::new());
    }

    #[test]
    fn rules_for_a_name_wait_when_it_holds_the_key_of_another_provider() {
        let key = stripe_key();
        let Plan::Fake(known) = plan("STRIPE_SECRET_KEY", &key, &|_| None) else {
            panic!("the rules know Stripe");
        };
        let pairs = [("ACME_API_KEY", key.as_str())];
        let to_acme = "[variables.ACME_API_KEY]\nhosts = [\"api.acme.example\"]\n\
                       sent_in = [\"query:key\"]\n";
        let fakes = planned(&pairs, to_acme, &[]);
        assert_eq!(fakes.names(), ["ACME_API_KEY"]);
        assert_eq!(fakes.secrets[0].hosts, known.hosts);
        assert_eq!(fakes.secrets[0].places, known.places);
        let hosts: Vec<&str> = fakes.open.iter().map(Destination::target).collect();
        assert_eq!(hosts, ["api.acme.example"]);

        let later = planned(&pairs, to_acme, &fakes.open);
        assert_eq!(later.open, Vec::<Destination>::new());
        let more = &later.secrets[0].hosts[known.hosts.len()..];
        assert_eq!(more, ["api.acme.example"]);
        assert_eq!(later.secrets[0].places, places(&["query:key"]));

        // The yes was for that key.
        let next = key.replace("aB3", "xY3");
        let next = planned(&[("ACME_API_KEY", &next)], to_acme, &fakes.open);
        assert_eq!(next.secrets[0].hosts, known.hosts);
        assert_eq!(next.open.len(), 1);

        let real = "[variables.\"ACME_*\"]\nfake = false\n";
        let fakes = planned(&pairs, real, &[]);
        assert_eq!(fakes.real, Vec::<String>::new());
        assert_eq!(fakes.secrets[0].hosts, known.hosts);
        let later = planned(&pairs, real, &fakes.open);
        assert_eq!(later.real, ["ACME_API_KEY"]);
        assert_eq!(later.open, Vec::<Destination>::new());
        // What nobody knows is what the name says.
        let unknown = planned(&[("ACME_API_KEY", MIXED)], real, &[]);
        assert_eq!(unknown.real, ["ACME_API_KEY"]);
        assert_eq!(unknown.open, Vec::<Destination>::new());
    }

    #[test]
    fn a_secret_under_two_names_needs_the_rules_for_both() {
        // Lines that refer to each other, and that later lines replace.
        let held = |name: &str| (name.to_owned(), Zeroizing::new(MIXED.to_owned()));
        let line = Variable {
            holds: vec![held("ACME_X"), held("OTHER_TOKEN")],
            ..variables(&[("LINE", &format!("zz{MIXED}zz"))]).remove(0)
        };
        let hosts = "hosts = [\"api.acme.example\"]\n";
        let rule = |name: &str| format!("[variables.\"{name}\"]\n{hosts}");
        for (policy, expected) in [
            (rule("ACME_*"), &[][..]),
            (rule("ACME_*") + &rule("OTHER_*"), &["api.acme.example"][..]),
        ] {
            let policy = Policy::parse(&policy).unwrap();
            let fakes = Fakes::plan(std::slice::from_ref(&line), &policy, &[]);
            let mut secrets = fakes.secrets.iter();
            let found = secrets.find(|secret| *secret.real == MIXED).unwrap();
            assert_eq!(found.hosts, expected);
        }
    }

    #[test]
    fn a_key_in_a_longer_value_does_not_get_real_because_of_a_rule() {
        let line = format!("Bearer {}", stripe_key());
        let to_acme = "[variables.ACME_LINE]\nhosts = [\"api.acme.example\"]\n";
        let fakes = planned(&[("ACME_LINE", &line)], to_acme, &[]);
        assert_eq!(fakes.real, Vec::<String>::new());
        assert_eq!(fakes.secrets[0].hosts, Vec::<String>::new());
        assert_eq!(fakes.open.len(), 1);
    }

    #[test]
    fn a_host_from_another_variable_waits_for_a_person() {
        let key = supabase_key();
        let pairs = [
            ("SUPABASE_SECRET_KEY", key.as_str()),
            ("SUPABASE_URL", "https://abcdefghij.supabase.co"),
        ];
        let fakes = planned(&pairs, "", &[]);
        let asked = Destination {
            key: Some("SUPABASE_SECRET_KEY".into()),
            host: "abcdefghij.supabase.co".into(),
            from: "SUPABASE_URL".into(),
            other: None,
        };
        assert_eq!(fakes.open, std::slice::from_ref(&asked));
        assert_eq!(fakes.secrets[0].hosts, Vec::<String>::new());

        // After a yes.
        let later = planned(&pairs, "", std::slice::from_ref(&asked));
        assert_eq!(later.secrets[0].hosts, ["abcdefghij.supabase.co"]);
        assert_eq!(later.open, Vec::<Destination>::new());

        // The yes was for that host only.
        let moved = [pairs[0], ("SUPABASE_URL", "https://klmnopqrst.supabase.co")];
        let later = planned(&moved, "", std::slice::from_ref(&asked));
        assert_eq!(later.secrets[0].hosts, Vec::<String>::new());
        assert_eq!(later.open.len(), 1);
    }

    #[test]
    fn nothing_the_command_gets_has_the_real_key_in_it() {
        let cache = tempfile::tempdir().unwrap();
        let key = stripe_key();
        let mut fakes = planned(&[("STRIPE_SECRET_KEY", &key)], "", &[]);
        let mut launch = Launch::from(Command::new("true"));
        launch.env("STRIPE_SECRET_KEY", &key);
        // The shell of an agent can have copies, by any name.
        launch.env("OLD_KEY", &key);
        launch.env("AUTH_LINE", format!("Bearer {key}"));
        launch.env("NODE_OPTIONS", "--no-warnings");
        fakes
            .apply(&mut launch, cache.path().join("proxy"))
            .unwrap();

        let given = launch.variables();
        assert!(given.values().all(|value| !value.contains(&key)));
        let fake = &given["STRIPE_SECRET_KEY"];
        assert!(envsift_proxy::is_fake(fake));
        assert_eq!(given["OLD_KEY"], *fake);
        assert_eq!(given["AUTH_LINE"], format!("Bearer {fake}"));
        assert!(given["HTTPS_PROXY"].contains("127.0.0.1"));
        assert!(given["NODE_OPTIONS"].starts_with("--no-warnings --require="));
        assert_eq!(given[BROKER_ENV], FAKE_KEYS);
        let finished = Finished {
            exit_code: 0,
            hidden: 0,
            looks_refused: true,
        };
        assert_eq!(fakes.finish(&finished).notes, Vec::<String>::new());
    }

    fn seen(host: &str, action: Action, reason: Option<Reason>) -> Seen {
        Seen {
            keys: vec!["A_KEY".into()],
            host: host.into(),
            action,
            reason,
            requests: 1,
        }
    }

    #[test]
    fn only_hosts_that_the_command_needed_are_asked_for() {
        let open = |key: Option<&str>, host: &str| Destination {
            key: key.map(str::to_owned),
            host: host.into(),
            from: "A_URL".into(),
            other: None,
        };
        let used = open(Some("A_KEY"), "a.example");
        let proxy = open(None, "http://proxy.example:8080");
        let all = vec![
            used.clone(),
            open(Some("B_KEY"), "b.example"),
            proxy.clone(),
        ];

        let stayed = seen("a.example", Action::KeptFake, Some(Reason::NotApproved));
        let result = report(&[stayed], all.clone(), false);
        assert_eq!(result.open, [used]);
        assert_eq!(result.notes, Vec::<String>::new());
        assert_eq!(result.uses[0].action, "kept-fake");
        assert_eq!(result.uses[0].reason.as_deref(), Some("not-approved"));

        // The proxy names a local service without `http://`.
        let local = open(Some("A_KEY"), "http://[::1]:54321");
        let stayed = seen("[::1]:54321", Action::KeptFake, Some(Reason::NotApproved));
        let result = report(&[stayed], vec![local.clone()], false);
        assert_eq!(result.open, [local]);

        // A person can name all hosts below one.
        let below = open(Some("A_KEY"), "*.a.example");
        let stayed = seen("eu.a.example", Action::KeptFake, Some(Reason::NotApproved));
        let result = report(&[stayed], vec![below.clone()], false);
        assert_eq!(result.open, [below]);

        // Whether the command could do without the real key does not show.
        let itself = open(Some("A_KEY"), "");
        let result = report(&[], vec![itself.clone()], false);
        assert_eq!(result.open, [itself]);

        let failed = seen("c.example", Action::Refused, Some(Reason::Unreachable));
        let result = report(&[failed], all, true);
        assert_eq!(result.open, [proxy]);
    }

    #[test]
    fn says_what_to_do_when_a_key_was_not_used() {
        let notes = |seen: &[Seen], refused: bool| report(seen, Vec::new(), refused).notes;
        let swapped = seen("a.example", Action::Swapped, None);
        assert_eq!(notes(&[], false), Vec::<String>::new());
        assert_eq!(
            notes(std::slice::from_ref(&swapped), true),
            Vec::<String>::new()
        );
        assert!(notes(&[], true)[0].contains("around EnvSift's proxy"));

        let wrong_host = seen("b.example", Action::KeptFake, Some(Reason::WrongHost));
        let found = notes(&[swapped, wrong_host], false);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].starts_with("A_KEY stayed fake at b.example"),
            "{found:?}"
        );
        assert!(found[0].contains("`hosts`"), "{found:?}");

        // A service on this computer without `http://` in the policy.
        for (host, next) in [
            (
                "127.0.0.1:48400",
                "write `http://127.0.0.1:48400` in `hosts`",
            ),
            ("a.example:80", "Use its `https://` address."),
        ] {
            let plain = seen(host, Action::KeptFake, Some(Reason::NotEncrypted));
            let found = notes(&[plain], false);
            assert!(found[0].contains(next), "{found:?}");
        }

        let many: Vec<Seen> = (0..9)
            .map(|n| {
                seen(
                    &format!("{n}.example"),
                    Action::KeptFake,
                    Some(Reason::WrongPlace),
                )
            })
            .collect();
        let found = notes(&many, false);
        assert_eq!(found.len(), MAX_NOTES + 1);
        assert!(found[MAX_NOTES].starts_with("4 more"), "{found:?}");
    }
}
