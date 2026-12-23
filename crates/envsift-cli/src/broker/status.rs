//! What keeps the agents of a project from its values, and what does not. Behind
//! `envsift agent status`, and for the terminal app. Names only.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use envsift_core::envfiles::is_env_file_name;
use envsift_core::scanner::Unreadable;
use envsift_core::scrub::is_sensitive;
use envsift_core::time::{iso_from_unix, now_unix};
use envsift_core::workspace::{App, Workspace, has_project};
use envsift_crypto::team::{self, Team};
use serde::Serialize;

use super::agreed::{Agreed, Destination};
use super::approvals::{Approvals, Request};
use super::audit::{self, Entry, Outcome};
use super::caller::is_agent;
use super::display::names;
use super::fakes::Fakes;
use super::gate::Needs;
use super::grants::Grants;
use super::policy::{self, Allow, FolderPolicy, Policy, canonical_env};
use super::values::{self, DEFAULT_ENV, EnvValues};
use super::{lock, pause, project_base, setup, unattended};
use crate::commands::Context;
use crate::error::CliError;
use crate::share::failed;
use crate::ui::plural;

/// Programs of agents, their names, and whether `envsift agent init` writes settings for them.
/// The others read `AGENTS.md`.
const AGENTS: &[(&str, &str, bool)] = &[
    ("claude", "Claude Code", true),
    ("codex", "Codex", false),
    ("cursor-agent", "Cursor", false),
    ("gemini", "Gemini CLI", false),
    ("opencode", "OpenCode", false),
    ("copilot", "GitHub Copilot", false),
];
/// How far back runs count, in seconds.
const RECENT: i64 = 7 * 24 * 60 * 60;

/// See the [module docs](self).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Absolute path of the repository, or of the folder outside of one.
    pub project: String,
    /// Since when a person has paused every agent (RFC 3339, UTC).
    pub paused: Option<String>,
    /// Whether this was asked inside a lock. Then the rest is empty: the lock hides it.
    pub inside_lock: bool,
    /// Whether this folder belongs to no project. Then nobody looked for env files.
    pub outside_project: bool,
    pub lock: Lock,
    /// Env files with secrets in them, relative to the root of the repository.
    pub secret_files: Vec<String>,
    /// The agents that EnvSift knows.
    pub agents: Vec<Agent>,
    /// What agents may do with each environment of the project.
    pub environments: Vec<Environment>,
    /// Development keys that commands of agents get fakes for.
    pub fake: Vec<String>,
    /// Development secrets that commands of agents get as they are.
    pub real: Vec<String>,
    /// Where real keys may go because a person agreed.
    pub hosts: Vec<Destination>,
    /// What agents ran here in the last seven days.
    pub runs: Runs,
    /// Commands that wait for a person, in every project.
    pub waiting: Vec<Request>,
    /// What to do, the most important first.
    pub gaps: Vec<Gap>,
    /// Env files that could not be read.
    #[serde(rename = "unreadable")]
    pub not_read_env_files: Vec<Unreadable>,
}

/// Whether `envsift agent run` works on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lock {
    pub available: bool,
    /// Why not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// What a person can do about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// An agent, and whether it was told how to work with env values here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    /// For example `Claude Code`.
    pub name: String,
    /// What starts it.
    pub program: String,
    /// Whether it is installed on this machine.
    pub found: bool,
    /// What `envsift agent init` would change for it.
    pub gaps: Vec<Gap>,
}

/// Something that is not protected, and the command that changes that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Gap {
    pub what: String,
    pub command: String,
}

/// What agents may do with an environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub name: String,
    pub allow: Allow,
    /// What is in its files that makes this stricter than the policy says, for example
    /// `a live key: STRIPE_SECRET_KEY`.
    pub because: Vec<String>,
    /// Until when agents need not ask (RFC 3339, UTC).
    pub granted_until: Option<String>,
    /// Other apps where a command has to ask, or gets nothing, although it does not have to here.
    /// The rest of this is about the folder that was looked at.
    pub asks_in: Vec<AsksIn>,
}

/// An app where commands of agents have to ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AsksIn {
    /// Relative to the root of the repository, `.` for the root.
    pub folder: String,
    /// See [`Environment::because`]. Empty when the policy there says so.
    pub because: Vec<String>,
}

impl Environment {
    pub fn new(name: &str, allow: Allow) -> Self {
        Self {
            name: name.to_owned(),
            allow,
            because: Vec::new(),
            granted_until: None,
            asks_in: Vec::new(),
        }
    }

    /// Applies what the gate would find in the values of a command.
    fn look_at(&mut self, policy: &Policy, loaded: &mut EnvValues, grants: &Grants) {
        // What only some commands get does not make the others ask.
        let all = &mut loaded.variables;
        all.retain(|variable| policy.rule_for(variable).commands.is_empty());
        let needs = Needs::new(policy, &self.name, loaded);
        if policy.allow(&self.name) == Allow::Auto {
            let mut linked = values::linked_envs(loaded);
            linked.retain(|env| policy.allow(env) != Allow::Auto);
            let linked = linked.iter().map(|env| format!("a link to {env}"));
            self.because = linked.collect();
            let keys = names(&needs.live_keys);
            match needs.live_keys.len() {
                0 => {}
                1 => self.because.push(format!("a live key: {keys}")),
                _ => self.because.push(format!("live keys: {keys}")),
            }
        }
        self.allow = if needs.denied.is_some() {
            Allow::Deny
        } else if needs.grants.is_empty() {
            Allow::Auto
        } else {
            Allow::Grant
        };
        // Without asking only while every one of them is open.
        let now = now_unix();
        let end = |env: &String| Some(grants.active(env, now)?.expires_at);
        let ends: Option<Vec<String>> = needs.grants.iter().map(end).collect();
        self.granted_until = ends.and_then(|ends| ends.into_iter().min());
    }
}

/// Commands with values that agents ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Runs {
    pub total: usize,
    /// How many of them came from inside a lock.
    pub locked: usize,
}

impl Runs {
    /// Whether agents here work in a lock.
    pub fn are_locked(&self) -> bool {
        self.total > 0 && self.locked == self.total
    }
}

/// Looks at the project in `ctx`.
pub fn collect(ctx: &Context) -> Result<Status, CliError> {
    let state = &ctx.paths.state;
    let base = project_base(&ctx.root);
    let project = base.to_string_lossy().into_owned();
    if lock::is_inside() {
        return Ok(Status {
            project,
            inside_lock: true,
            ..Status::default()
        });
    }
    if !is_project(&ctx.root) {
        let mut status = Status {
            project,
            outside_project: true,
            paused: pause::since(state),
            lock: look_at_lock(),
            waiting: waiting(state, &base),
            ..Status::default()
        };
        status.gaps = gaps(&status, 0, unattended::is_on(state));
        return Ok(status);
    }
    let workspace =
        Workspace::discover(&base).map_err(|error| failed("env_files", error.to_string()))?;
    let not_read_env_files = workspace.not_read_env_files.clone();
    let folders = policy::folders(state, &ctx.root)?;
    let loose_rules: usize = folders.iter().map(|folder| folder.untrusted().len()).sum();
    let policy = FolderPolicy::combine(folders.clone());
    let hosts = Agreed::for_base(state, &project).list();
    let grants = Grants::for_base(state, &project);
    let since = iso_from_unix(now_unix() - RECENT);
    let mut status = Status {
        paused: pause::since(state),
        lock: look_at_lock(),
        secret_files: secret_files(&workspace),
        agents: agents(&setup::plan(&base)),
        environments: environments(ctx, &workspace, &policy, &project),
        runs: runs(&audit::read(state)?, &base, &since),
        waiting: waiting(state, &base),
        project,
        ..Status::default()
    };
    // Team values need the person's key, and reading a page must not ask for it.
    if !Team::exists(&ctx.root) && policy.allow(DEFAULT_ENV) != Allow::Deny {
        let mut loaded = values::from_files(&ctx.root, DEFAULT_ENV)?;
        let policy = rules_for(state, folders, &loaded)?;
        if policy.allow(DEFAULT_ENV) != Allow::Deny {
            let fakes = Fakes::plan(&loaded.variables, &policy, &hosts);
            status.fake = fakes.names();
            status.real = fakes.real;
        }
        let mut environments = status.environments.iter_mut();
        if let Some(environment) = environments.find(|it| it.name == DEFAULT_ENV) {
            environment.look_at(&policy, &mut loaded, &grants);
        }
    }
    let mut environments = status.environments.iter_mut();
    let default = environments.find(|it| it.name == DEFAULT_ENV);
    if let Some(environment) = default.filter(|it| it.allow == Allow::Auto) {
        environment.asks_in = asks_in(state, &workspace, &ctx.root, &grants);
    }
    status.hosts = hosts;
    status.not_read_env_files = not_read_env_files;
    status.gaps = gaps(&status, loose_rules, unattended::is_on(state));
    Ok(status)
}

/// The policy for the values in `loaded`. As for a command, a file of another folder brings the
/// rules of that folder.
fn rules_for(
    state: &Path,
    folders: Vec<FolderPolicy>,
    loaded: &EnvValues,
) -> Result<Policy, CliError> {
    let others = policy::folders_beside(state, &folders, &loaded.real_files)?;
    Ok(FolderPolicy::combine([folders, others].concat()))
}

/// The apps outside of `here` where a command without a named environment has to ask now, each with
/// its own rules. Leaves out folders with a team: only the key of the person opens those values.
fn asks_in(state: &Path, workspace: &Workspace, here: &Path, grants: &Grants) -> Vec<AsksIn> {
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let here = real(here);
    let has_files = |app: &App| {
        let mut files = workspace.env_files.iter();
        !app.env_files.is_empty()
            || files.any(|file| !file.is_example() && file.directory() == app.dir)
    };
    let look = |folder: &Path| -> Result<Environment, CliError> {
        let folders = policy::folders(state, folder)?;
        // Not from the disk again: that reads the whole repository for every app.
        let mut loaded = values::from_workspace(workspace.clone(), folder, DEFAULT_ENV)?;
        let policy = rules_for(state, folders, &loaded)?;
        let mut environment = Environment::new(DEFAULT_ENV, policy.allow(DEFAULT_ENV));
        environment.look_at(&policy, &mut loaded, grants);
        Ok(environment)
    };
    let apps = workspace.apps.iter();
    // Libraries do not run by themselves.
    let apps = apps.filter(|app| (app.is_app || app.dir.is_empty()) && has_files(app));
    let found = apps.filter_map(|app| {
        let folder = real(&workspace.root.join(&app.dir));
        if folder == here || Team::exists(&folder) {
            return None;
        }
        let because = match look(&folder) {
            Ok(environment) => {
                let asks = environment.allow != Allow::Auto && environment.granted_until.is_none();
                asks.then_some(environment.because)?
            }
            // A command there does not run at all, and the others still count.
            Err(_) => vec!["its env files or its policy cannot be read".to_owned()],
        };
        let folder = if app.dir.is_empty() { "." } else { &app.dir };
        Some(AsksIn {
            folder: folder.to_owned(),
            because,
        })
    });
    found.collect()
}

/// Whether there is something to look at. That reads all that is below the folder, so the home
/// folder does not count.
fn is_project(folder: &Path) -> bool {
    let real = |path: &Path| fs::canonicalize(path).ok();
    let is_home = || BaseDirs::new().is_some_and(|base| real(base.home_dir()) == real(folder));
    let has_env_file = || {
        let mut files = fs::read_dir(folder).into_iter().flatten().flatten();
        files.any(|file| file.file_name().to_str().is_some_and(is_env_file_name))
    };
    has_project(folder) || (has_env_file() && !is_home())
}

/// Commands that wait for a person, those of this project first.
fn waiting(state: &Path, base: &Path) -> Vec<Request> {
    let mut waiting = Approvals::new(state).list_pending();
    Request::sort(&mut waiting, base);
    waiting
}

fn look_at_lock() -> Lock {
    match lock::check() {
        Ok(()) => Lock {
            available: true,
            ..Lock::default()
        },
        Err(error) => {
            let advice = error.advice();
            let why = advice.why.map(|why| format!("{}: {why}", error.message()));
            Lock {
                available: false,
                why: Some(why.unwrap_or_else(|| error.message())),
                next: advice.next,
            }
        }
    }
}

fn secret_files(workspace: &Workspace) -> Vec<String> {
    let files = workspace.env_files.iter().filter(|file| !file.is_example());
    let files = files.filter(|file| {
        let entries = &file.document.entries;
        entries.iter().any(|entry| {
            let mut readings = entry.readings();
            readings.any(|value| is_sensitive(&entry.key, value))
        })
    });
    files.map(|file| file.path.clone()).collect()
}

fn agents(plan: &Result<Vec<setup::FileChange>, CliError>) -> Vec<Agent> {
    let gaps = |has_settings: bool| -> Vec<Gap> {
        let texts: Vec<String> = match plan {
            Ok(changes) => changes
                .iter()
                .filter_map(|change| match change.path {
                    setup::CLAUDE_SETTINGS if has_settings => Some("may open env files"),
                    setup::MCP_JSON if has_settings => Some("does not know EnvSift's tools"),
                    setup::AGENTS_MD => Some("was not told to use EnvSift"),
                    _ => None,
                })
                .map(str::to_owned)
                .collect(),
            Err(error) => vec![error.message()],
        };
        let gap = |what| Gap {
            what,
            command: "envsift agent init".to_owned(),
        };
        texts.into_iter().map(gap).collect()
    };
    AGENTS
        .iter()
        .map(|(program, name, has_settings)| Agent {
            name: (*name).to_owned(),
            program: (*program).to_owned(),
            found: is_installed(program),
            gaps: gaps(*has_settings),
        })
        .collect()
}

fn is_installed(program: &str) -> bool {
    let path = env::var_os("PATH").unwrap_or_default();
    let endings: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd"]
    } else {
        &[""]
    };
    env::split_paths(&path).any(|folder: PathBuf| {
        let mut files = endings
            .iter()
            .map(|ending| folder.join(format!("{program}{ending}")));
        files.any(|file| file.is_file())
    })
}

fn environments(
    ctx: &Context,
    workspace: &Workspace,
    policy: &Policy,
    project: &str,
) -> Vec<Environment> {
    let files = workspace.env_files.iter().filter(|file| !file.is_example());
    let mut names: BTreeSet<String> = files
        .map(|file| match file.environment.as_str() {
            "default" | "local" => DEFAULT_ENV.to_owned(),
            other => canonical_env(other),
        })
        .collect();
    if let Ok(team) = Team::load(&ctx.root) {
        names.extend(team.environments().unwrap_or_default());
    }
    names.retain(|name| team::is_valid_env_name(name));
    let grants = Grants::for_base(&ctx.paths.state, project);
    let now = now_unix();
    names
        .into_iter()
        .map(|name| Environment {
            granted_until: grants.active(&name, now).map(|grant| grant.expires_at),
            ..Environment::new(&name, policy.allow(&name))
        })
        .collect()
}

fn runs(entries: &[Entry], base: &Path, since: &str) -> Runs {
    let here = entries.iter().filter(|entry| {
        entry.outcome == Outcome::Ran
            && entry.time.as_str() >= since
            && Path::new(&entry.project).starts_with(base)
            && entry.caller.as_deref().is_some_and(is_agent)
    });
    here.fold(Runs::default(), |runs, entry| Runs {
        total: runs.total + 1,
        locked: runs.locked + usize::from(entry.locked),
    })
}

fn gaps(status: &Status, loose_rules: usize, is_unattended: bool) -> Vec<Gap> {
    let mut gaps = Vec::new();
    let mut add = |what: String, command: &str| {
        let command = command.to_owned();
        gaps.push(Gap { what, command });
    };
    if status.paused.is_some() {
        add("agents are paused".to_owned(), "envsift agent resume");
    }
    if !status.waiting.is_empty() {
        let (count, verb) = match status.waiting.len() {
            1 => ("1 command".to_owned(), "waits"),
            count => (plural(count, "command"), "wait"),
        };
        let what = format!("{count} {verb} for your answer");
        add(what, "envsift agent approve");
    }
    let mut found = status.agents.iter().filter(|agent| agent.found);
    let agent = found.next();
    if status.lock.available && !status.secret_files.is_empty() && !status.runs.are_locked() {
        let program = agent.map_or("claude", |agent| agent.program.as_str());
        let files = plural(status.secret_files.len(), "env file");
        let what = format!("an agent without a lock can open {files} with secrets");
        add(what, &format!("envsift agent run -- {program}"));
    }
    let not_told = agent
        .into_iter()
        .chain(found)
        .filter(|agent| !agent.gaps.is_empty());
    let not_told: Vec<&str> = not_told.map(|agent| agent.name.as_str()).collect();
    if !not_told.is_empty() {
        let what = format!("not set up yet: {}", not_told.join(", "));
        add(what, "envsift agent init");
    }
    if loose_rules > 0 {
        let rules = plural(loose_rules, "rule");
        let what = format!("{rules} in .envsift/agent.toml count only after you trust them");
        add(what, "envsift agent trust");
    }
    if is_unattended {
        let what = "a command that sets ENVSIFT_UNATTENDED=1 is never asked about";
        add(what.to_owned(), "envsift agent unattended off");
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::caller::Person;
    use crate::config::Paths;
    use crate::output::Output;

    fn agent(program: &str, gaps: usize) -> Agent {
        let gap = Gap {
            what: "may open env files".into(),
            command: "envsift agent init".into(),
        };
        Agent {
            name: program.to_uppercase(),
            program: program.into(),
            found: true,
            gaps: vec![gap; gaps],
        }
    }

    fn commands(status: &Status) -> Vec<String> {
        let gaps = gaps(status, 0, false).into_iter();
        gaps.map(|gap| gap.command).collect()
    }

    #[test]
    fn says_what_to_do_first() {
        let mut status = Status {
            secret_files: vec![".env".into()],
            agents: vec![agent("codex", 1)],
            ..Status::default()
        };
        // Without a lock on this machine nobody is told to use it.
        assert_eq!(commands(&status), ["envsift agent init"]);
        status.lock.available = true;
        assert_eq!(
            commands(&status),
            ["envsift agent run -- codex", "envsift agent init"]
        );
        status.agents = vec![agent("codex", 0)];
        status.runs = Runs {
            total: 2,
            locked: 1,
        };
        assert_eq!(commands(&status), ["envsift agent run -- codex"]);
        status.runs.locked = 2;
        assert_eq!(commands(&status), Vec::<String>::new());
        status.paused = Some("2026-12-22T10:00:00Z".into());
        assert_eq!(commands(&status), ["envsift agent resume"]);
        let all = gaps(&status, 2, true);
        assert_eq!(all.len(), 3);
        assert!(all[1].what.starts_with("2 rules in"), "{all:?}");
    }

    #[test]
    fn says_what_the_files_make_of_an_environment() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let live = ["sk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        fs::write(project.path().join(".env"), format!("STRIPE_KEY={live}\n")).unwrap();
        let mut loaded = values::from_files(project.path(), DEFAULT_ENV).unwrap();
        let grants = Grants::for_base(state.path(), "/no/shop");
        let mut look = |policy: &str| {
            let mut environment = Environment::new(DEFAULT_ENV, Allow::Auto);
            let policy = Policy::parse(policy).unwrap();
            environment.look_at(&policy, &mut loaded, &grants);
            environment
        };
        let asks = look("");
        assert_eq!(asks.allow, Allow::Grant);
        assert_eq!(asks.because, ["a live key: STRIPE_KEY"]);
        assert_eq!(asks.granted_until, None);
        assert_eq!(look("live_keys = \"deny\"").allow, Allow::Deny);
        let auto = look("live_keys = \"auto\"");
        assert_eq!((auto.allow, auto.because.len()), (Allow::Auto, 0));

        let person = Person::for_tests();
        grants.grant(&person, DEFAULT_ENV, 5, now_unix()).unwrap();
        assert!(look("").granted_until.is_some());
    }

    #[test]
    fn names_the_other_apps_that_ask() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let live = ["sk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        let package = r#"{"scripts":{"start":"node index.js"}}"#;
        write("package.json", r#"{"workspaces":["apps/*"]}"#);
        write("apps/api/package.json", package);
        write("apps/api/.env", "PORT=3000\n");
        write("apps/web/package.json", package);
        write("apps/web/.env", &format!("STRIPE_KEY={live}\n"));
        fs::create_dir(root.join(".git")).unwrap();
        let ctx = |folder: &str| Context {
            output: Output::plain(),
            paths: Paths {
                config: state.path().join("config"),
                state: state.path().to_path_buf(),
            },
            root: root.join(folder),
        };
        let development = |folder: &str| {
            let mut status = collect(&ctx(folder)).unwrap();
            assert_eq!(status.environments.len(), 1);
            status.environments.remove(0)
        };
        let because = vec!["a live key: STRIPE_KEY".to_owned()];
        let web = AsksIn {
            folder: "apps/web".into(),
            because: because.clone(),
        };
        for folder in ["", "apps/api"] {
            let found = development(folder);
            assert_eq!(found.allow, Allow::Auto);
            assert_eq!(found.asks_in, std::slice::from_ref(&web));
        }
        // Here it is the app itself that asks.
        let found = development("apps/web");
        assert_eq!((found.allow, found.because), (Allow::Grant, because));
        assert_eq!(found.asks_in.len(), 0);

        // Each app has rules of its own. One with broken rules does not hide the others.
        write("apps/web/.envsift/agent.toml", "live_keys = \"deny\"\n");
        assert_eq!(development("").asks_in, [web]);
        write("apps/api/.envsift/agent.toml", "live_keys = \n");
        let folders = development("").asks_in.into_iter().map(|it| it.folder);
        assert_eq!(folders.collect::<Vec<_>>(), ["apps/api", "apps/web"]);
    }

    #[test]
    fn counts_the_runs_of_agents_here() {
        let entry = |caller: &str, project: &str, time: &str, locked: bool| {
            let mut entry = Entry::new("exec", Path::new(project), "development", "a", "a");
            entry.caller = Some(caller.into());
            entry.time = time.into();
            entry.locked = locked;
            entry.outcome = Outcome::Ran;
            entry
        };
        let (new, old) = ("2026-12-20T10:00:00Z", "2026-12-01T10:00:00Z");
        let entries = [
            entry("Codex", "/no/shop/apps/web", new, true),
            entry("Codex", "/no/shop", new, false),
            entry("Codex", "/no/shop", old, false),
            entry("Codex", "/no/other", new, false),
            entry("a person", "/no/shop", new, false),
        ];
        let found = runs(&entries, Path::new("/no/shop"), "2026-12-15T10:00:00Z");
        assert_eq!((found.total, found.locked), (2, 1));
        assert!(!found.are_locked());
    }

    #[test]
    fn knows_what_an_agent_was_not_told() {
        let change = |path| setup::FileChange {
            path,
            before: None,
            after: String::new(),
        };
        let plan = vec![change(setup::MCP_JSON), change(setup::AGENTS_MD)];
        let found = agents(&Ok(plan));
        let texts = |agent: &Agent| -> Vec<String> {
            agent.gaps.iter().map(|gap| gap.what.clone()).collect()
        };
        assert_eq!(
            texts(&found[0]),
            [
                "does not know EnvSift's tools",
                "was not told to use EnvSift"
            ]
        );
        assert_eq!(texts(&found[1]), ["was not told to use EnvSift"]);
        assert_eq!(texts(&agents(&Ok(Vec::new()))[0]), Vec::<String>::new());
    }
}
