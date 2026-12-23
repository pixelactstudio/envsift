//! The one gate for values: every command that hands them to a process asks here first.
//!
//! [`release`] applies the policy, asks a person when needed, loads the values and builds the
//! scrubber for the output. [`Release::finish`] writes the log entry.
//!
//! Commands of agents get fake keys where that works (see [`super::fakes`]).
//!
//! Approval is needed for environments whose rule is `grant` and for live keys in any
//! environment. It comes from an active grant, from the person at this terminal, from the
//! question the MCP client shows, or from the approval queue.

use std::path::Path;
use std::time::Duration;

use anstream::eprintln;
use envsift_core::envfiles::canonical;
use envsift_core::rules::rules;
use envsift_core::scrub::{Scrubber, is_sensitive};
use envsift_core::shape::KeyMode;
use envsift_core::time::now_unix;
use sha2::{Digest, Sha256};

use super::agreed::{Agreed, Destination};
use super::approvals::{Answer, Approvals, Question, capitalized};
use super::audit::{self, Approval, Entry, Outcome};
use super::caller::{BROKER_ENV, Caller, Person, refuse_agents};
use super::display::{FEW_NAMES, command_line, first_names, printable, shorten};
use super::fakes::Fakes;
use super::grants::Grants;
use super::lock::{self, Launch};
use super::pause;
use super::policy::{self, Allow, Policy};
use super::process::Finished;
use super::unattended;
use super::values::{self, EnvValues, Variable};
use super::{hex, project_base};
use crate::commands::Context;
use crate::commands::trace::cache_dir;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::failed;

/// How many seconds a command waits for an answer from the approval queue.
pub const WAIT_ENV: &str = "ENVSIFT_APPROVAL_WAIT";
const DEFAULT_WAIT: Duration = Duration::from_secs(60);
/// The same over MCP. Many clients give up after 60 seconds, and then nobody hears what to do.
const MAX_MCP_WAIT: Duration = Duration::from_secs(45);
/// How long "for 15 minutes" is.
const GRANT_MINUTES: u32 = 15;
/// Added when a command says that nobody is there, but nothing confirms it.
const NOT_A_SERVER: &str = ". The environment says that nobody is here to ask, but this does not \
    look like a CI job, a container or a server. If it is one, a person can run \
    `envsift agent unattended on` there once";
/// Longest command line in a question. The person is told when something is cut off.
const MAX_SHOWN: usize = 2000;
/// Longest reason in an error; it lists the live keys.
const MAX_REASON: usize = 160;
/// What the answer to a question about hosts depends on, besides the question.
const ABOUT_HOSTS: &str = "hosts";

/// A command that wants the values of an environment.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// `exec` or `mcp`, for the log.
    pub via: &'a str,
    /// Environment name.
    pub env: &'a str,
    /// Program and arguments.
    pub argv: &'a [String],
    /// Key for team values.
    pub identity: Option<&'a Path>,
    /// Whether the command gets fake keys, whoever runs it. Commands of agents always do.
    pub fake_keys: bool,
}

/// Asks the person behind an MCP client. `None` when the client cannot ask, or when its answer
/// would not count.
pub type AskInClient<'a> = &'a mut dyn FnMut(&Question) -> Result<Option<bool>, CliError>;

/// Values that may be used now, and what hides them in the output.
pub struct Release {
    /// The values. Give them to the command and nothing else.
    pub values: EnvValues,
    /// Hides every secret of the project.
    pub scrubber: Scrubber,
    /// Variables that the policy keeps from this command.
    left_out: Vec<String>,
    fakes: Option<Fakes>,
    question: Question,
    entry: Entry,
}

impl Release {
    /// What the person and the agent should know before the command runs. The first few names,
    /// or all of them when `has_all`.
    pub fn notes(&self, has_all: bool) -> Vec<String> {
        let Question { fake, real, .. } = &self.question;
        let limit = if has_all { usize::MAX } else { FEW_NAMES };
        let mut notes = Vec::new();
        if !fake.is_empty() {
            let mut note = format!("Fake keys: {}.", first_names(fake, limit));
            if !real.is_empty() {
                note = format!("{note} Real values: {}.", first_names(real, limit));
            }
            if fake.len().max(real.len()) > limit {
                note += if self.question.via == "mcp" {
                    " `env_describe` names all secrets."
                } else {
                    " `--verbose` names all of them."
                };
            }
            notes.push(note);
        }
        if !self.left_out.is_empty() {
            notes.push(format!(
                "Left out: {}. The policy gives them to other commands only.",
                first_names(&self.left_out, limit)
            ));
        }
        notes.extend(
            self.values
                .unclear()
                .map(|unclear| capitalized(&unclear) + "."),
        );
        notes
    }

    /// Puts the values into the environment of the command.
    pub fn apply(&mut self, ctx: &Context, launch: &mut Launch) -> Result<(), CliError> {
        for variable in &self.values.variables {
            launch.env(&variable.name, variable.value.as_str());
        }
        let Some(fakes) = &mut self.fakes else {
            launch.env(BROKER_ENV, "1");
            return Ok(());
        };
        let cache = cache_dir(&ctx.paths.state, &|name: &str| std::env::var_os(name));
        fakes.apply(launch, cache.join("proxy"))
    }

    /// Writes the log entry of the finished command. Returns what the person and the agent should
    /// know about its keys.
    pub fn finish(mut self, ctx: &Context, finished: &Finished) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(fakes) = self.fakes.take() {
            let report = fakes.finish(finished);
            notes = report.notes;
            self.entry.uses = report.uses;
            if !report.open.is_empty() {
                notes.push(ask_for_hosts(ctx, self.question, report.open));
            }
        }
        self.entry.exit_code = Some(finished.exit_code);
        self.entry.hidden = finished.hidden;
        log(ctx, &self.entry);
        notes
    }
}

/// Puts the hosts that a finished command wanted to use in the queue. Returns what to tell it.
fn ask_for_hosts(ctx: &Context, question: Question, hosts: Vec<Destination>) -> String {
    let texts: Vec<String> = hosts.iter().map(Destination::text).collect();
    let wish = texts.join(" and to ");
    let question = Question {
        destinations: hosts,
        grants: Vec::new(),
        live_keys: Vec::new(),
        ..question
    };
    let queue = Approvals::new(&ctx.paths.state);
    // One request for all the commands that need the same.
    let mut waiting = queue.list_pending().into_iter();
    let known = waiting.find(|request| {
        let known = &request.question;
        known.is_about_hosts()
            && known.project == question.project
            && known.destinations == question.destinations
    });
    let asked = known.map_or_else(|| queue.ask(question, ABOUT_HOSTS), Ok);
    match asked {
        Ok(asked) if queue.wait(&asked, Duration::ZERO) == Some(Answer::Denied) => {
            format!("A person did not agree to {wish}.")
        }
        Ok(asked) => format!(
            "Nobody has agreed yet to {wish}. A person can do that with `envsift agent approve \
             {}` in their own terminal. Then run the command again.",
            asked.id
        ),
        Err(error) => format!("Nobody has agreed yet to {wish}. {error}"),
    }
}

/// Decides whether `request` may have its values, and loads them.
pub fn release(
    ctx: &Context,
    request: &Request<'_>,
    ask_in_client: Option<AskInClient<'_>>,
) -> Result<Release, CliError> {
    let caller = Caller::detect(&ctx.paths.state);
    let policy = policy::in_force(ctx)?;
    let refused = pause::check(&caller, &ctx.paths.state)
        .err()
        .or_else(|| (policy.allow(request.env) == Allow::Deny).then(|| denied(request.env)));
    if let Some(error) = refused {
        let (scrubber, _) = values::scrub_set(ctx, request.identity, None, None)?;
        let entry = new_entry(ctx, request, &caller, &scrubber);
        return Err(refuse(ctx, entry, Outcome::Denied, error));
    }
    let (mut loaded, identities) = values::load(ctx, request.env, request.identity)?;
    let policy = policy::in_force_for(ctx, &loaded.real_files)?;
    let (scrubber, _) =
        values::scrub_set(ctx, request.identity, identities.as_ref(), Some(&loaded))?;
    let mut left_out = Vec::new();
    loaded.variables.retain(|variable| {
        let is_given = policy.rule_for(variable).allows_command(request.argv);
        if !is_given {
            left_out.push(variable.label());
        }
        is_given
    });
    let mut entry = new_entry(ctx, request, &caller, &scrubber);
    entry.variables = loaded.labels();

    let needs = Needs::new(&policy, request.env, &loaded);
    if let Some(what) = &needs.denied {
        return Err(refuse(ctx, entry, Outcome::Denied, denied(what)));
    }
    let project = project_base(&ctx.root).to_string_lossy().into_owned();
    let mut agreed = Agreed::for_base(&ctx.paths.state, &project).list();
    let mut fakes = (request.fake_keys || caller.gets_fake_keys())
        .then(|| Fakes::plan(&loaded.variables, &policy, &agreed));
    let mut question = Question {
        project,
        folder: printable(&entry.project),
        via: request.via.to_owned(),
        caller: caller.label().to_owned(),
        env: request.env.to_owned(),
        command: shorten(&command_line(request.argv, &scrubber), MAX_SHOWN),
        variables: loaded.variables.len(),
        names: entry.variables.clone(),
        live_keys: needs.live_keys,
        grants: needs.grants,
        fake: Vec::new(),
        real: Vec::new(),
        destinations: Vec::new(),
    };
    if let Some(fakes) = &fakes {
        question.destinations.clone_from(&fakes.open);
        name_fakes(fakes, &mut question, &mut entry);
    }
    if question.grants.is_empty() {
        entry.approval = Some(Approval::Policy);
    } else {
        match approve(ctx, request, &caller, &question, ask_in_client) {
            Ok(approval) => entry.approval = Some(approval),
            Err(error) => return Err(refuse(ctx, entry, Outcome::NotGranted, error)),
        }
    }
    // Only these come from somebody who has seen the hosts.
    let is_seen = matches!(
        entry.approval,
        Some(Approval::Person | Approval::PersonForMinutes | Approval::Client)
    );
    if let Some(fakes) = fakes.as_mut().filter(|_| is_seen) {
        agreed.append(&mut fakes.open);
        *fakes = Fakes::plan(&loaded.variables, &policy, &agreed);
        name_fakes(fakes, &mut question, &mut entry);
    }
    entry.outcome = Outcome::Ran;
    Ok(Release {
        values: loaded,
        scrubber,
        left_out,
        fakes,
        question,
        entry,
    })
}

/// Says in the question and in the log which values are fakes.
fn name_fakes(fakes: &Fakes, question: &mut Question, entry: &mut Entry) {
    question.fake = fakes.names();
    question.real.clone_from(&fakes.real);
    entry.fake.clone_from(&question.fake);
}

/// Refuses everything while a person has paused the agents.
pub fn refuse_when_paused(ctx: &Context) -> Result<(), CliError> {
    pause::check(&Caller::detect(&ctx.paths.state), &ctx.paths.state)
}

/// Refuses an environment that the policy denies, for tools that only describe it.
pub fn refuse_if_denied(ctx: &Context, env: &str) -> Result<(), CliError> {
    if policy::in_force(ctx)?.allow(env) == Allow::Deny {
        return Err(denied(env));
    }
    Ok(())
}

/// The same for values that are loaded: a file can be in a folder with rules of its own.
pub fn refuse_if_denied_there(ctx: &Context, loaded: &EnvValues) -> Result<(), CliError> {
    if policy::in_force_for(ctx, &loaded.real_files)?.allow(&loaded.env) == Allow::Deny {
        return Err(denied(&loaded.env));
    }
    Ok(())
}

/// Writing the values of a protected environment to a plain file is for people.
pub fn refuse_plain_copy(ctx: &Context, env: &str) -> Result<(), CliError> {
    let is_paused = pause::since(&ctx.paths.state).is_some();
    if !is_paused && policy::in_force(ctx)?.allow(env) == Allow::Auto {
        return Ok(());
    }
    refuse_agents(&format!("write {env} values to a file"))
}

fn new_entry(ctx: &Context, request: &Request<'_>, caller: &Caller, scrubber: &Scrubber) -> Entry {
    let program = request.argv.first().map_or("", String::as_str);
    let line = command_line(request.argv, scrubber);
    let mut entry = Entry::new(request.via, &ctx.root, request.env, program, &line);
    entry.caller = Some(caller.label().to_owned());
    entry.locked = lock::works_for().is_some();
    entry
}

fn refuse(ctx: &Context, mut entry: Entry, outcome: Outcome, error: CliError) -> CliError {
    entry.outcome = outcome;
    log(ctx, &entry);
    error
}

/// A log that cannot be written is reported on stderr but does not fail the command.
fn log(ctx: &Context, entry: &Entry) {
    if let Err(error) = audit::append(&ctx.paths.state, entry) {
        ctx.output
            .warn(&format!("could not write the agent log: {error}"));
    }
}

fn denied(what: &str) -> CliError {
    failed(
        "agent_denied",
        format!(
            "the policy does not allow the use of {what} values; a person can change it in \
             {}/{} and run `envsift agent trust`",
            envsift_crypto::team::DIR,
            policy::FILE
        ),
    )
}

/// What stands between a command and the values.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Needs {
    /// Environments that need an active grant. Empty when nobody has to approve.
    pub(super) grants: Vec<String>,
    /// Names of the live keys that need approval.
    pub(super) live_keys: Vec<String>,
    /// What the policy forbids, for example `staging`.
    pub(super) denied: Option<String>,
}

impl Needs {
    pub(super) fn new(policy: &Policy, env: &str, loaded: &EnvValues) -> Self {
        let mut needs = Self::default();
        let mut envs = vec![env.to_owned()];
        envs.extend(values::linked_envs(loaded));
        for env in envs {
            match policy.allow(&env) {
                Allow::Auto => {}
                Allow::Grant => needs.grants.push(env),
                Allow::Deny => needs.denied = Some(env),
            }
        }
        if policy.live_keys() == Allow::Auto {
            return needs;
        }
        needs.live_keys = loaded
            .variables
            .iter()
            .filter(|variable| {
                let mut held = variable.holds.iter();
                let mut names = variable.secrets_from().into_iter();
                is_live_key(&variable.name, &variable.value)
                    || held.any(|(name, value)| is_live_key(name, value))
                    || names.any(|name| is_live_key(name, &variable.value))
            })
            .map(Variable::label)
            .collect();
        if needs.live_keys.is_empty() {
            return needs;
        }
        if policy.live_keys() == Allow::Deny {
            needs.denied = Some("live key".to_owned());
        } else if needs.grants.is_empty() {
            needs.grants.push(env.to_owned());
        }
        needs
    }
}

/// Whether a value can move real money or touch real users: the provider says it is a live key, or
/// the name or the value says so.
fn is_live_key(name: &str, value: &str) -> bool {
    if let Some(rule) = rules().provider_rule(name, value) {
        match rule.mode {
            _ if !rule.is_secret() => return false,
            Some(KeyMode::Live) => return true,
            Some(KeyMode::Test) => return false,
            None => {}
        }
    }
    let named = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| {
            matches!(
                part.to_ascii_uppercase().as_str(),
                "LIVE" | "PROD" | "PRODUCTION"
            )
        });
    let marked = value.starts_with("live_") || value.contains("_live_");
    (named || marked) && is_sensitive(name, value)
}

/// Finds or asks for the approval. An error means that the command must not run.
fn approve(
    ctx: &Context,
    request: &Request<'_>,
    caller: &Caller,
    question: &Question,
    ask_in_client: Option<AskInClient<'_>>,
) -> Result<Approval, CliError> {
    let grants = Grants::for_project(&ctx.paths.state, &ctx.root);
    let is_open = || {
        let now = now_unix();
        let mut envs = question.grants.iter();
        envs.all(|env| grants.active(env, now).is_some())
    };
    if is_open() {
        return Ok(Approval::Grant);
    }
    if *caller == Caller::Unattended {
        return Ok(Approval::Unattended);
    }
    if let Some(ask) = ask_in_client {
        match ask(question)? {
            Some(true) => return Ok(Approval::Client),
            Some(false) => return Err(not_approved(&question.env)),
            None => {}
        }
    } else if *caller == Caller::Person {
        let person = Person::at_terminal()?;
        return ask_here(ctx, &person, &grants, question);
    }
    let approval = ask_in_queue(ctx, request, caller, question.clone())?;
    // The answer can be for some minutes there too.
    Ok(if is_open() {
        Approval::PersonForMinutes
    } else {
        approval
    })
}

fn ask_here(
    ctx: &Context,
    person: &Person,
    grants: &Grants,
    question: &Question,
) -> Result<Approval, CliError> {
    let answer = person.ask(&format!(
        "{}\n\nRun it? {}",
        question.text(),
        question.choices(GRANT_MINUTES)
    ))?;
    let approval = match answer.as_str() {
        "y" | "yes" => Approval::Person,
        "t" => {
            for env in &question.grants {
                grants.grant(person, env, GRANT_MINUTES, now_unix())?;
            }
            Approval::PersonForMinutes
        }
        _ => return Err(not_approved(&question.env)),
    };
    if !question.destinations.is_empty() {
        let agreed = Agreed::for_base(&ctx.paths.state, &question.project);
        agreed.add(person, &question.destinations)?;
    }
    Ok(approval)
}

fn ask_in_queue(
    ctx: &Context,
    request: &Request<'_>,
    caller: &Caller,
    question: Question,
) -> Result<Approval, CliError> {
    let env = question.env.clone();
    let reasons = question.reasons().join("; ");
    let reason = if reasons.is_empty() {
        reasons
    } else {
        format!(" ({})", shorten(&reasons, MAX_REASON))
    };
    let queue = Approvals::new(&ctx.paths.state);
    let asked = queue.ask(question, &fingerprint(ctx, request))?;
    let patience = patience(request.via, process_env(WAIT_ENV).as_deref());
    if !patience.is_zero() && !ctx.output.is_quiet() {
        eprintln!(
            "Waiting for a person to run `envsift agent approve {}` in their own terminal \
             (up to {} seconds).",
            asked.id,
            patience.as_secs()
        );
    }
    match queue.wait(&asked, patience) {
        Some(Answer::Allowed) => Ok(Approval::Person),
        Some(Answer::Denied) => Err(not_approved(&env)),
        None => {
            let unconfirmed = *caller == Caller::Unknown && unattended::is_requested();
            Err(failed(
                "agent_not_granted",
                format!(
                    "using the {env} values needs approval{reason}. Ask the person you work for \
                     to run `envsift agent approve {}` in their own terminal, then run the same \
                     command again{}",
                    asked.id,
                    if unconfirmed { NOT_A_SERVER } else { "" }
                ),
            ))
        }
    }
}

/// How long a command waits for an answer. `wish` is what [`WAIT_ENV`] says.
fn patience(via: &str, wish: Option<&str>) -> Duration {
    let wish = wish.and_then(|seconds| seconds.trim().parse().ok());
    let patience = wish.map_or(DEFAULT_WAIT, Duration::from_secs);
    if via == "mcp" {
        patience.min(MAX_MCP_WAIT)
    } else {
        patience
    }
}

fn not_approved(env: &str) -> CliError {
    failed(
        "agent_not_granted",
        format!("a person did not approve running this with the {env} values"),
    )
}

/// Everything that must stay the same between the question and the run.
fn fingerprint(ctx: &Context, request: &Request<'_>) -> String {
    let folder = canonical(&ctx.root);
    let folder = folder.to_string_lossy();
    let mut hash = Sha256::new();
    let parts = [&*folder, request.via, request.env];
    for part in parts
        .into_iter()
        .chain(request.argv.iter().map(String::as_str))
    {
        // The length keeps `a b` and `ab` with other neighbours apart.
        hash.update(part.len().to_le_bytes());
        hash.update(part.as_bytes());
    }
    hex(&hash.finalize())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::process::Command;

    use tempfile::TempDir;
    use zeroize::Zeroizing;

    use super::*;
    use crate::broker::values::Source;

    fn values(env: &str, pairs: &[(&str, &str)]) -> EnvValues {
        EnvValues {
            env: env.into(),
            source: Source::Files,
            variables: pairs
                .iter()
                .map(|(name, value)| Variable {
                    name: (*name).into(),
                    value: Zeroizing::new((*value).into()),
                    other_reading: None,
                    defined_in: vec![".env".into()],
                    holds: Vec::new(),
                    holds_changed: BTreeSet::new(),
                })
                .collect(),
            files: Vec::new(),
            real_files: Vec::new(),
            workspace: None,
        }
    }

    fn needs(policy: &str, env: &str, pairs: &[(&str, &str)]) -> Needs {
        let policy = Policy::parse(policy).unwrap();
        Needs::new(&policy, env, &values(env, pairs))
    }

    fn live_key() -> String {
        ["sk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_")
    }

    /// What an agent gets for `argv` in a project with these files.
    fn released(files: &[(&str, &str)], argv: &[&str]) -> (TempDir, Context, Release) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context {
            output: crate::output::Output::plain(),
            paths: crate::config::Paths {
                config: dir.path().join("config"),
                state: dir.path().join("state"),
            },
            root: dir.path().join("project"),
        };
        for (path, text) in files {
            let path = ctx.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_owned()).collect();
        let request = Request {
            via: "mcp",
            env: "development",
            argv: &argv,
            identity: None,
            fake_keys: true,
        };
        let release = release(&ctx, &request, None).unwrap();
        (dir, ctx, release)
    }

    /// It fills in `${NAME}`.
    const NEXT: (&str, &str) = ("package.json", r#"{"dependencies": {"next": "16"}}"#);

    #[test]
    fn no_value_has_the_real_key_of_a_fake_in_it() {
        let key = ["sk", "test", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        let env = "AUTH=Bearer ${STRIPE_SECRET_KEY}\n\
                   FALLBACK=${ENVSIFT_NOT_SET:-${NOTE}}\n\
                   LINK=https://me:${STRIPE_SECRET_KEY}@example.com/\n\
                   NOTE=${STRIPE_SECRET_KEY}\n\
                   PORT=3000\n";
        let env = format!("{env}STRIPE_SECRET_KEY={key}\n");
        let (_dir, ctx, mut release) = released(&[NEXT, (".env", &env)], &["true"]);
        let copies = ["AUTH", "FALLBACK", "LINK", "NOTE"];
        let mut faked = copies
            .map(|name| format!("{name} (from STRIPE_SECRET_KEY)"))
            .to_vec();
        faked.push("STRIPE_SECRET_KEY".into());
        assert_eq!(release.question.fake, faked);
        assert_eq!(release.question.real, Vec::<String>::new());
        assert_eq!(release.entry.fake, faked);

        let mut launch = Launch::from(Command::new("true"));
        release.apply(&ctx, &mut launch).unwrap();
        let given = launch.variables();
        assert!(given.values().all(|value| !value.contains(&key)));
        let fake = &given["STRIPE_SECRET_KEY"];
        assert!(envsift_proxy::is_fake(fake));
        assert_eq!(given["AUTH"], format!("Bearer {fake}"));
        assert_eq!(given["LINK"], format!("https://me:{fake}@example.com/"));
        assert_eq!([&given["NOTE"], &given["FALLBACK"]], [fake, fake]);
        assert_eq!(given["PORT"], "3000");
        let finished = Finished {
            exit_code: 0,
            hidden: 0,
            looks_refused: false,
        };
        release.finish(&ctx, &finished);
    }

    #[test]
    fn a_key_is_fake_while_its_hosts_wait_for_a_person() {
        let key = ["acme", "AbCdEfGhIjKlMnOpQrStUvWx12345678"].join("-");
        let env = format!("ACME_API_KEY={key}\n");
        for (name, more) in [
            ("ACME_API_KEY", ""),
            ("ACME_API_KEY", "fake = false\n"),
            ("ACME_*", ""),
            ("ACME_*", "fake = false\n"),
        ] {
            let rule = format!("[variables.\"{name}\"]\nhosts = [\"api.acme.example\"]\n{more}");
            let files = [
                (".env", env.as_str()),
                (".envsift/agent.toml", rule.as_str()),
            ];
            let (_dir, ctx, mut release) = released(&files, &["true"]);
            assert_eq!(release.question.fake, ["ACME_API_KEY"], "{rule}");
            assert_eq!(release.question.real, Vec::<String>::new(), "{rule}");
            let mut launch = Launch::from(Command::new("true"));
            release.apply(&ctx, &mut launch).unwrap();
            let given = launch.variables();
            assert!(given.values().all(|value| !value.contains(&key)), "{rule}");
            assert!(envsift_proxy::is_fake(&given["ACME_API_KEY"]), "{rule}");
            let finished = Finished {
                exit_code: 0,
                hidden: 0,
                looks_refused: false,
            };
            release.finish(&ctx, &finished);
        }
    }

    #[test]
    fn a_note_names_a_few_values_and_the_log_all() {
        let password = |name: &str| format!("{name}_PASSWORD=hunter2hunter2\n");
        let names = ["A", "B", "C", "D", "E"];
        let key = ["sk", "test", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        let env = names.map(password).concat() + &format!("STRIPE_SECRET_KEY={key}\n");
        let (_dir, _, release) = released(&[(".env", &env)], &["true"]);
        let few = "Fake keys: STRIPE_SECRET_KEY. Real values: A_PASSWORD, B_PASSWORD, C_PASSWORD \
                   and 2 more. `env_describe` names all secrets.";
        assert_eq!(release.notes(false), [few]);
        let all = "Fake keys: STRIPE_SECRET_KEY. Real values: A_PASSWORD, B_PASSWORD, C_PASSWORD, \
                   D_PASSWORD, E_PASSWORD.";
        assert_eq!(release.notes(true), [all]);
        assert_eq!(release.entry.variables.len(), 6);
    }

    #[test]
    fn an_mcp_client_hears_what_to_do_before_it_gives_up() {
        let seconds = |via: &str, wish: Option<&str>| patience(via, wish).as_secs();
        assert_eq!((seconds("exec", None), seconds("mcp", None)), (60, 45));
        for (wish, exec, mcp) in [("90", 90, 45), ("10", 10, 10), ("0", 0, 0)] {
            assert_eq!(seconds("exec", Some(wish)), exec);
            assert_eq!(seconds("mcp", Some(wish)), mcp);
        }
    }

    #[test]
    fn a_secret_under_another_name_is_still_that_secret() {
        let env = "DB_PASSWORD=hunter2hunter2\nNOTE=<${DB_PASSWORD}>\nPORT=3000\n";
        let names = ["DB_PASSWORD", "NOTE (from DB_PASSWORD)"];
        let (_dir, _, release) = released(&[NEXT, (".env", env)], &["true"]);
        assert_eq!(release.question.real, names);
        assert_eq!(release.entry.variables, [names[0], names[1], "PORT"]);

        let rule = "[variables.DB_PASSWORD]\ncommands = [\"npm test\"]\n";
        let files = [NEXT, (".env", env), (".envsift/agent.toml", rule)];
        let (_dir, _, release) = released(&files, &["true"]);
        assert_eq!(release.values.names(), ["PORT"]);
        let notes = release.notes(false);
        let left_out = format!("Left out: {}.", names.join(", "));
        assert!(notes[0].starts_with(&left_out), "{notes:?}");
        let (_dir, _, release) = released(&files, &["npm", "test"]);
        assert_eq!(release.values.names(), ["DB_PASSWORD", "NOTE", "PORT"]);
    }

    #[test]
    fn says_which_values_are_not_clear() {
        let env = "PHRASE=abc#def\nPORT=3000\n";
        let (_dir, _, release) = released(&[(".env", env)], &["true"]);
        let notes = release.notes(false);
        assert!(notes[0].starts_with("Tools do not agree on the value of PHRASE,"));
        let (_dir, _, release) = released(&[NEXT, (".env", env)], &["true"]);
        assert_eq!(release.notes(false), Vec::<String>::new());
    }

    #[test]
    fn development_values_need_nobody() {
        let test_key = ["sk", "test", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        let pairs = [("PORT", "3000"), ("STRIPE_SECRET_KEY", test_key.as_str())];
        assert_eq!(needs("", "development", &pairs), Needs::default());
    }

    #[test]
    fn live_keys_need_approval_in_any_file() {
        let live = live_key();
        let pairs = [("PORT", "3000"), ("STRIPE_SECRET_KEY", live.as_str())];
        let found = needs("", "development", &pairs);
        assert_eq!(found.live_keys, ["STRIPE_SECRET_KEY"]);
        assert_eq!(found.grants, ["development"]);
        assert_eq!(found.denied, None);

        let allowed = needs("live_keys = \"auto\"", "development", &pairs);
        assert_eq!(allowed, Needs::default());
        let forbidden = needs("live_keys = \"deny\"", "development", &pairs);
        assert_eq!(forbidden.denied.as_deref(), Some("live key"));

        // Only the name of the other variable says that it is a live key.
        let mut copied = values("development", &[("NOTE", "hunter2hunter2")]);
        let secret = Zeroizing::new("hunter2hunter2".to_owned());
        copied.variables[0].holds = vec![("PROD_DB_PASSWORD".into(), secret)];
        let found = Needs::new(&Policy::default(), "development", &copied);
        assert_eq!(found.live_keys, ["NOTE (from PROD_DB_PASSWORD)"]);
    }

    #[test]
    fn names_can_mark_a_live_key() {
        assert!(is_live_key(
            "PROD_DATABASE_URL",
            "postgres://app:hunter2hunter2@db/app"
        ));
        assert!(is_live_key("MOLLIE_KEY", "live_hunter2hunter2"));
        assert!(!is_live_key("PRODUCTION_URL", "https://example.com"));
        assert!(!is_live_key("PRODUCT_TOKEN", "hunter2hunter2"));
        assert!(!is_live_key("LIVE_RELOAD", "enabled"));
        let publishable = ["pk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        assert!(!is_live_key("STRIPE_PUBLISHABLE_KEY", &publishable));
    }

    #[test]
    fn protected_environments_need_a_grant() {
        let found = needs("", "production", &[("A", "1")]);
        assert_eq!(found.grants, ["production"]);
        assert_eq!(found.live_keys, Vec::<String>::new());
        let auto = "[environments.production]\nallow = \"auto\"\n";
        assert_eq!(needs(auto, "production", &[("A", "1")]), Needs::default());
    }

    #[test]
    fn links_need_the_approval_of_their_target() {
        let mut loaded = values("development", &[("A", "1")]);
        loaded.files = vec![".env.local".into()];
        loaded.real_files = vec!["/app/.env.production".into()];
        let found = Needs::new(&Policy::default(), "development", &loaded);
        assert_eq!(found.grants, ["production"]);
    }

    #[test]
    fn an_approval_is_for_one_command() {
        let ctx = |root: &str| Context {
            output: crate::output::Output::plain(),
            paths: crate::config::Paths {
                config: "config".into(),
                state: "state".into(),
            },
            root: root.into(),
        };
        let print = |root: &str, env: &str, argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|word| (*word).to_owned()).collect();
            let request = Request {
                via: "exec",
                env,
                argv: &argv,
                identity: None,
                fake_keys: false,
            };
            fingerprint(&ctx(root), &request)
        };
        let base = print("/no/app", "production", &["npm", "test"]);
        assert_eq!(base, print("/no/app", "production", &["npm", "test"]));
        for other in [
            print("/no/other", "production", &["npm", "test"]),
            print("/no/app", "staging", &["npm", "test"]),
            print("/no/app", "production", &["npm test"]),
            print("/no/app", "production", &["npm", "test", "--force"]),
        ] {
            assert_ne!(base, other);
        }
    }
}
