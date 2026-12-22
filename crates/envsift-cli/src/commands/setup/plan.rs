//! What `envsift setup` knows before it asks anything.
//!
//! [`collect`] reads the example file, the values that are already there and every source of new
//! ones, and decides for each variable whether it is set, ready to be written, needed from a
//! person, or optional. It prints and writes nothing.
//!
//! Variables that the code reads but the example file does not have count too: all of them when
//! there is no example file, else those that the app needs.
//!
//! A value comes from the first of: `--from` files, team mode, `@from compose:`, `@generate`, a
//! generator named in a comment, the example file, a Compose service that fits the name, and the
//! generator of a well known secret. A secret that another app of the repository has already is
//! not made twice, because apps that share its name share it. Guesses are only used for variables
//! the app needs; for optional ones they are offers, because a value can switch a feature on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use envsift_core::compose::{self, COMPOSE_FILES, Service};
use envsift_core::loader::Loader;
use envsift_core::needs::Need;
use envsift_core::parser::parse;
use envsift_core::rules::{known_var, known_vars, rules};
use envsift_core::scanner::scan_source;
use envsift_core::schema::{
    self, Certainty, Generate, GenerateError, SchemaItem, ValueType, service_word, split_url,
};
use regex::Regex;
use zeroize::Zeroizing;

use super::SetupArgs;
use super::apps::Job;
use super::code::Code;
use super::stand_in::{Local, is_stand_in, is_weak_secret};
use crate::commands::Context;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::{read_optional, relative, resolve};
use crate::share::select::{self, matches};
use crate::share::team_env;
use crate::ui::Spinner;

/// With at most this many undecided blank variables, `setup` asks for all of them. Larger files
/// list every feature of the app, so it only asks for what something says is needed.
const ASK_ALL_LIMIT: usize = 10;

/// Names and values of one env file.
pub type Values = Vec<(String, Zeroizing<String>)>;

/// The values of env files, by the name of the file.
type FileValues = Vec<(String, Values)>;

/// Where a value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A file passed with `--from`, or the env file of another app.
    File(String),
    /// Team mode (`.envsift/<env>.env`).
    Team,
    /// A compose service.
    Compose(String),
    /// Random text, from `@generate`, a comment or a well known name.
    Generated,
    /// The value in the example file.
    Default,
    /// Typed by the user.
    Input,
    /// Already in the file.
    Current,
}

impl Source {
    /// Short label for JSON, for example `compose:db`.
    pub fn label(&self) -> String {
        match self {
            Self::File(name) => format!("file:{name}"),
            Self::Team => "team".to_owned(),
            Self::Compose(service) => format!("compose:{service}"),
            Self::Generated => "generated".to_owned(),
            Self::Default => "default".to_owned(),
            Self::Input => "input".to_owned(),
            Self::Current => "current".to_owned(),
        }
    }
}

/// A suggested value.
#[derive(Clone)]
pub struct Proposal {
    /// The value. Only [`Entry::shown`] decides what of it may be printed.
    pub value: Zeroizing<String>,
    /// Where it came from.
    pub source: Source,
    /// Only offered when a person is asked, because nothing says that the app needs a value.
    pub offer: bool,
}

/// What is known about one variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// This file has a value already.
    Set(String),
    /// The proposal can be written without asking. With the reason to write it, for when that
    /// does not happen.
    Ready(String),
    /// The app needs a value that only a person can give, and why.
    Needed(String),
    /// Blank, and nothing says that the app needs it.
    Optional,
}

/// One variable of the example file.
pub struct Entry {
    /// What the example file says.
    pub item: SchemaItem,
    /// What to do about it.
    pub state: State,
    /// The best value found, when there is one.
    pub proposal: Option<Proposal>,
    /// Whether that value is the example's and only stands in for a key of one's own.
    pub is_stand_in: bool,
}

impl Entry {
    /// Whether the proposal can be written without asking.
    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    /// Whether typing a value for this variable has to be hidden: its name says so, or the value
    /// that is suggested does.
    pub fn hides_input(&self) -> bool {
        let secret_value = |proposal: &Proposal| {
            split_url(&proposal.value).is_some_and(|url| url.password.is_some())
                || rules().is_secret_value(&self.item.name, &proposal.value)
        };
        // `REDIS_AUTH` is a password, `ENABLE_AUTH=true` a switch.
        let is_switch = |proposal: &Proposal| matches!(proposal.value.as_str(), "true" | "false");
        let is_login = self.item.name.rsplit('_').next() == Some("AUTH")
            && !self.proposal.as_ref().is_some_and(is_switch);
        self.item.sensitive || is_login || self.proposal.as_ref().is_some_and(secret_value)
    }

    /// The proposal as it may appear on a screen: a value that is in the project for everybody to
    /// read or that was just typed. Secrets are left out; of a URL only the address is shown.
    pub fn shown(&self) -> Option<String> {
        let proposal = self.proposal.as_ref()?;
        let open = matches!(
            proposal.source,
            Source::Default | Source::Compose(_) | Source::Input
        );
        if !open {
            return None;
        }
        if !self.hides_input() {
            return Some(proposal.value.as_str().to_owned());
        }
        let url = split_url(&proposal.value)?;
        let port = url.port.map(|port| format!(":{port}")).unwrap_or_default();
        let password = url.password.map(|_| "••••@").unwrap_or_default();
        // The path of a web address can be the secret (webhooks); of a database it is its name.
        let path = if url.scheme.starts_with("http") {
            ""
        } else {
            url.path.split(['?', '#']).next().unwrap_or_default()
        };
        Some(format!(
            "{}://{password}{}{port}{path}",
            url.scheme, url.host
        ))
    }
}

/// Services of one compose file.
pub struct ComposeFile {
    /// Path as people see it, for `docker compose -f`.
    pub name: String,
    /// Its services.
    pub services: Vec<Service>,
}

/// Everything `setup` found out. Holds values, so it is never serialized.
pub struct Plan {
    /// The command that runs this setup again, when it is safe to copy.
    pub command: Option<String>,
    /// The app, when `--app` or `--all` picked it.
    pub app: Option<String>,
    /// The example file, for example `.env.example`.
    pub example: String,
    /// Whether there is no such file, so that all variables come from the code.
    pub is_from_code: bool,
    /// Variables that the code reads and that no example file has.
    pub unlisted: Vec<String>,
    /// The file to write, relative to the folder of the command.
    pub file: String,
    /// Path of that file.
    pub target: PathBuf,
    /// Whether that file is in git, and nobody named it.
    pub is_public: bool,
    /// Whether a person named that file with `--out`.
    pub is_named: bool,
    /// Folder with the `.gitignore` for it.
    pub repository: PathBuf,
    /// That file when it exists, then the others that the app loads, the strongest first, relative
    /// to the folder of the command.
    pub files: Vec<String>,
    /// Env files that are loaded together with it, the strongest first.
    pub loaded: Vec<PathBuf>,
    /// What reads them.
    pub loader: Loader,
    /// Every variable, in the order of the example file.
    pub entries: Vec<Entry>,
    /// Compose files of the project.
    pub composes: Vec<ComposeFile>,
    /// Problems worth telling, none of which stop the setup.
    pub warnings: Vec<String>,
}

impl Plan {
    /// Positions of the entries `wanted` accepts.
    pub fn positions(&self, wanted: impl Fn(&Entry) -> bool) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| wanted(entry))
            .map(|(at, _)| at)
            .collect()
    }

    /// The variables of this plan that belong in the example file and are not there.
    pub fn undocumented(&self) -> Vec<String> {
        let names = self.entries.iter().map(|entry| &entry.item.name);
        let names = names.filter(|name| self.unlisted.contains(name));
        names.cloned().collect()
    }
}

/// Everything proposals are made from.
struct Sources<'a> {
    files: &'a [(String, Values)],
    /// Env files of the other apps.
    others: &'a [(String, Values)],
    /// The same without the values that everybody can read in the repository.
    private: &'a [(String, Values)],
    team: Option<&'a Values>,
    composes: &'a [ComposeFile],
    local: &'a Local,
    /// Variables the compose files read, such as `POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}`.
    compose_reads: &'a BTreeSet<String>,
}

/// How to make a random value. Tests pass their own.
type Generator<'a> = &'a dyn Fn(Generate) -> Result<String, GenerateError>;

/// Reads the project and decides what to do about every variable.
pub fn collect(ctx: &Context, args: &SetupArgs, job: &Job) -> Result<Plan, CliError> {
    let example = job.template.name.clone();
    let target = &job.template.target;
    let mut warnings = job.template.warnings.clone();
    let is_from_code = job.template.is_from_code;
    let spinner = Spinner::start(ctx.output, "Reading what the code needs");
    let read;
    let code = if let Some(code) = &job.scanned {
        code
    } else {
        read = Code::read(job)?;
        &read
    };
    let mut items = job.template.schema.items.clone();
    if is_from_code {
        items.clear();
    } else if job.only_read && !items.is_empty() {
        keep_read(&mut items, job, code, &example)?;
    }

    let (current, from) = read_current(ctx, args, job)?;
    let public = read_files(job, &job.public)?;
    let blank = undecided(&items);
    let is_start = items.is_empty();
    let unlisted = unlisted(job, code, &items, &current, &public);
    let names: Vec<String> = unlisted.keys().map(|name| format!("{name}=")).collect();
    items.extend(schema::parse(&names.join("\n")).items);
    if items.is_empty() {
        return Err(CliError::Usage(format!(
            "{example} lists no variables; nothing to set up"
        )));
    }
    keep_only(&mut items, &args.only)?;
    let open = items.iter().filter(|item| {
        item.certainty != Certainty::Decorator && find_value(&current, &item.name).is_none()
    });
    let evidence = code.needs(&open.map(|item| item.name.clone()).collect());
    drop(spinner);

    let others = read_files(job, &job.others)?;
    let private = without_public(&others, &public);
    let (composes, compose_reads) = read_composes(job, &current, &mut warnings);
    let local = read_local(job);
    let team = read_team(ctx, args, &mut warnings);
    let is_open =
        |name: &&String| !evidence.contains_key(*name) && find_value(&current, name).is_none();
    // Without anybody to ask, nobody can say whether the app needs a name that its example does
    // not have.
    let asks_unlisted = is_from_code || !(args.yes || args.dry_run);
    let file = job.file();
    let known = Known {
        is_named: !args.only.is_empty(),
        example: &example,
        file: &file,
        current: &current,
        evidence: &evidence,
        unlisted: &unlisted,
        ask_listed: blank <= ASK_ALL_LIMIT,
        ask_unlisted: asks_unlisted
            && blank + unlisted.keys().filter(is_open).count() <= ASK_ALL_LIMIT,
        sources: Sources {
            files: &from,
            others: &others,
            private: &private,
            team: team.as_ref(),
            composes: &composes,
            local: &local,
            compose_reads: &compose_reads,
        },
    };
    let is_wanted = |name: &String| evidence.get(name).is_none_or(|need| need.required);
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let entry = known.entry(item)?;
        // Large repositories read hundreds of names that no example has and that nobody misses.
        let is_unlisted = unlisted.contains_key(&entry.item.name);
        let is_shown = known.is_named || (is_start && is_wanted(&entry.item.name));
        if is_shown || !is_unlisted || entry.state != State::Optional {
            entries.push(entry);
        }
    }
    let unlisted = unlisted.keys().filter(|name| is_wanted(name));
    Ok(Plan {
        command: job.command(ctx, args),
        app: (!job.apps.is_empty()).then(|| job.apps.join(", ")),
        is_from_code,
        unlisted: unlisted.cloned().collect(),
        example,
        file,
        target: target.clone(),
        is_public: job.place.is_public,
        is_named: args.out.is_some(),
        repository: job.repository.clone(),
        files: current.into_iter().map(|(file, _)| file).collect(),
        loaded: job.loaded.clone(),
        loader: job.loader,
        entries,
        composes,
        warnings,
    })
}

/// Everything that decides about one variable.
struct Known<'a> {
    /// Whether the person named the variables with `--only`.
    is_named: bool,
    example: &'a str,
    /// The file to write.
    file: &'a str,
    current: &'a [(String, Values)],
    evidence: &'a BTreeMap<String, Need>,
    /// What no example has, with the place in the code that reads it.
    unlisted: &'a BTreeMap<String, String>,
    /// Whether there are so few undecided variables that all of them are asked for.
    ask_listed: bool,
    ask_unlisted: bool,
    sources: Sources<'a>,
}

impl Known<'_> {
    fn entry(&self, item: SchemaItem) -> Result<Entry, CliError> {
        let local = self.sources.local;
        if let Some((holder, value)) = find_value(self.current, &item.name) {
            let proposal = (holder == self.file).then(|| Proposal {
                value: value.clone(),
                source: Source::Current,
                offer: false,
            });
            return Ok(Entry {
                state: State::Set(holder.to_owned()),
                is_stand_in: proposal.is_some() && is_stand_in(&item, value, local),
                proposal,
                item,
            });
        }
        let example = self.example;
        let evidence = self.evidence.get(&item.name);
        let place = self.unlisted.get(&item.name);
        let is_emptied = self.is_emptied(&item, evidence);
        // The example has a value, and the person does not want it.
        let is_off = is_emptied && !item.example.trim().is_empty();
        let reason = match place {
            _ if is_off => None,
            Some(place) => unlisted_reason(place, evidence, self.ask_unlisted),
            None => needed(&item, evidence, self.ask_listed, example),
        };
        let proposal = propose(&item, reason.is_some(), &self.sources, &Generate::generate)
            .map_err(|error| failed("generate", error.to_string()))?
            .map(|it| Proposal {
                offer: it.offer || is_off || self.is_weak_default(&item, &it),
                ..it
            });
        let ready = proposal.as_ref().filter(|proposal| !proposal.offer);
        let state = match (reason, ready) {
            (Some(reason), Some(_)) => State::Ready(reason),
            (None, Some(_)) => State::Ready(match place {
                Some(place) => format!("{place} reads it"),
                None => format!("{example} has a value for it"),
            }),
            (Some(reason), None) if !is_emptied => State::Needed(reason),
            (_, None) => State::Optional,
        };
        let default = ready.filter(|proposal| proposal.source == Source::Default);
        Ok(Entry {
            is_stand_in: default.is_some_and(|it| is_stand_in(&item, &it.value, local)),
            item,
            state,
            proposal,
        })
    }

    /// Whether the value is a password from the example that everybody knows, and nothing on this
    /// machine takes it. The report counts it as a problem, so nobody gets it without asking.
    fn is_weak_default(&self, item: &SchemaItem, proposal: &Proposal) -> bool {
        proposal.source == Source::Default
            && !self.sources.compose_reads.contains(&item.name)
            && is_weak_secret(item, &proposal.value, self.sources.local)
    }

    /// Whether a person left the variable empty, for example to switch something off: the file has
    /// it without a value, and nothing says that the app needs one. Whoever names it, or hands in
    /// a value for it, wants one.
    fn is_emptied(&self, item: &SchemaItem, evidence: Option<&Need>) -> bool {
        let has = |values: &Values| values.iter().any(|(name, _)| *name == item.name);
        let mut own = self.current.iter().filter(|(file, _)| file == self.file);
        let is_given = self.sources.files.iter().any(|(_, values)| has(values))
            || self.sources.team.is_some_and(has);
        own.any(|(_, values)| has(values))
            && !self.is_named
            && !is_given
            && needed(item, evidence, false, self.example).is_none()
    }
}

/// What the code reads and no example file has, with the first place that reads it. Without an
/// example file that is everything.
fn unlisted(
    job: &Job,
    code: &Code,
    items: &[SchemaItem],
    current: &[(String, Values)],
    public: &[(String, Values)],
) -> BTreeMap<String, String> {
    if !job.lists_code {
        return BTreeMap::new();
    }
    let mut reads = code.reads();
    if job.template.is_from_code {
        return reads;
    }
    let mut known: BTreeSet<&str> = items.iter().map(|item| item.name.as_str()).collect();
    let values = public.iter().flat_map(|(_, values)| values);
    known.extend(values.map(|(name, _)| name.as_str()));
    reads.retain(|name, _| !known.contains(name.as_str()) && find_value(current, name).is_none());
    reads
}

/// Number of blank variables that nothing in the example file decides about.
fn undecided(items: &[SchemaItem]) -> usize {
    items
        .iter()
        .filter(|item| item.certainty == Certainty::Unknown && item.default_value().is_none())
        .count()
}

/// Leaves out what the code of the app does not read. Its example file is for other apps too.
fn keep_read(
    items: &mut Vec<SchemaItem>,
    job: &Job,
    code: &Code,
    example: &str,
) -> Result<(), CliError> {
    let read = code.names();
    items.retain(|item| read.contains(item.name.as_str()));
    if items.is_empty() && code.reads().is_empty() {
        let app = job.apps.join(", ");
        return Err(
            CliError::Usage(format!("{app} reads none of the variables in {example}"))
                .next_step("it needs no env file, or an example file of its own"),
        );
    }
    Ok(())
}

/// Applies `--only`: names, or patterns with `*`.
fn keep_only(items: &mut Vec<SchemaItem>, only: &[String]) -> Result<(), CliError> {
    if only.is_empty() {
        return Ok(());
    }
    select::check(only, items.iter().map(|item| item.name.as_str()))?;
    items.retain(|item| only.iter().any(|pattern| matches(pattern, &item.name)));
    Ok(())
}

/// The env files at `paths` that exist, by their name relative to the base of the job.
fn read_files<'a>(
    job: &Job,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<FileValues, CliError> {
    let mut files = Vec::new();
    for path in paths {
        if let Some(text) = read_optional(path)? {
            let text = Zeroizing::new(text);
            files.push((relative(&job.base, path), job.loader.pairs(&parse(&text))));
        }
    }
    Ok(files)
}

/// The values in `files` that are not in a `public` file for the same variable.
fn without_public(files: &[(String, Values)], public: &[(String, Values)]) -> FileValues {
    let public: BTreeSet<(&str, &str)> = public
        .iter()
        .flat_map(|(_, values)| values)
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let is_private =
        |pair: &&(String, Zeroizing<String>)| !public.contains(&(pair.0.as_str(), pair.1.as_str()));
    files
        .iter()
        .map(|(file, values)| {
            (
                file.clone(),
                values.iter().filter(is_private).cloned().collect(),
            )
        })
        .collect()
}

/// The first file with a value for `name` that is not blank.
fn find_value<'a>(
    files: &'a [(String, Values)],
    name: &str,
) -> Option<(&'a str, &'a Zeroizing<String>)> {
    files.iter().find_map(|(file, values)| {
        let (_, value) = values
            .iter()
            .find(|(key, value)| key == name && !value.is_empty())?;
        Some((file.as_str(), value))
    })
}

/// The env files that the app loads, with the one to write first, because only a value in there can
/// be changed here. And the files from `--from`.
fn read_current(
    ctx: &Context,
    args: &SetupArgs,
    job: &Job,
) -> Result<(FileValues, FileValues), CliError> {
    let target = &job.template.target;
    let beside = job.loaded.iter().filter(|path| *path != target);
    let mut current = read_files(job, std::iter::once(target).chain(beside))?;
    let mut from = Vec::new();
    for path in &args.from {
        from.push(read_from(ctx, path, job.loader)?);
    }
    // Whoever names both files wants a copy, also of what the app has from another file.
    if args.out.is_some() {
        let own = job.file();
        for (_, values) in current.iter_mut().filter(|(file, _)| *file != own) {
            values.retain(|(name, _)| find_value(&from, name).is_none());
        }
    }
    Ok((current, from))
}

/// A file passed with `--from`. Unlike other sources it has to exist.
fn read_from(ctx: &Context, path: &Path, loader: Loader) -> Result<(String, Values), CliError> {
    let name = path.display().to_string();
    let text = std::fs::read_to_string(resolve(ctx, path))
        .map(Zeroizing::new)
        .map_err(|error| CliError::io(format!("reading {name}"), error))?;
    Ok((name, loader.pairs(&parse(&text))))
}

/// The compose files of the app and of the repository, with `${VAR}` resolved from the shell and
/// the values that are there, and the names of the variables they read.
fn read_composes(
    job: &Job,
    current: &[(String, Values)],
    warnings: &mut Vec<String>,
) -> (Vec<ComposeFile>, BTreeSet<String>) {
    let lookup = |name: &str| {
        process_env(name).or_else(|| {
            let (_, value) = find_value(current, name)?;
            Some(value.as_str().to_owned())
        })
    };
    parse_composes(job, &lookup, warnings)
}

/// The same files without the values that are there, to tell what a service takes by itself.
fn read_local(job: &Job) -> Local {
    let items = &job.template.schema.items;
    let example = |name: &str| {
        let item = items.iter().find(|item| item.name == name)?;
        item.default_value().map(str::to_owned)
    };
    // Whoever reads the files first tells what is wrong with them.
    let read = |lookup: &dyn Fn(&str) -> Option<String>| {
        let (composes, _) = parse_composes(job, lookup, &mut Vec::new());
        composes
    };
    Local {
        fixed: read(&|_| None),
        filled: read(&example),
    }
}

fn parse_composes(
    job: &Job,
    lookup: &dyn Fn(&str) -> Option<String>,
    warnings: &mut Vec<String>,
) -> (Vec<ComposeFile>, BTreeSet<String>) {
    let mut composes = Vec::new();
    let mut reads = BTreeSet::new();
    let paths = job
        .services
        .iter()
        .flat_map(|folder| COMPOSE_FILES.iter().map(|name| folder.join(name)));
    for path in paths {
        let Ok(Some(text)) = read_optional(&path) else {
            continue;
        };
        let name = relative(&job.base, &path);
        reads.extend(
            scan_source(&name, &text)
                .into_iter()
                .map(|usage| usage.variable),
        );
        match compose::parse(&text, &lookup) {
            Ok(services) => composes.push(ComposeFile { name, services }),
            Err(error) => warnings.push(format!("{name}: {error}")),
        }
    }
    (composes, reads)
}

/// Team values when the project uses team mode and this machine can open them.
fn read_team(ctx: &Context, args: &SetupArgs, warnings: &mut Vec<String>) -> Option<Values> {
    if !team_env::exists(&ctx.root) {
        return None;
    }
    match team_env::decrypt(ctx, args.env.as_deref(), args.identity.as_deref()) {
        Ok(team) => {
            ctx.output.detail(&format!(
                "Using {} team values from {}",
                team.values.len(),
                team.env
            ));
            Some(team.values)
        }
        Err(error) => {
            warnings.push(format!("team values are not available: {error}"));
            None
        }
    }
}

/// Why the app needs the variable, or `None` when nothing says so. A decorator is a decision, so
/// it wins; then the code, which is never out of date; then the words in the example file.
fn needed(
    item: &SchemaItem,
    evidence: Option<&Need>,
    ask_all: bool,
    example: &str,
) -> Option<String> {
    if item.certainty == Certainty::Decorator {
        return item.required.then(|| format!("required in {example}"));
    }
    if let Some(need) = evidence.filter(|need| need.required) {
        return Some(format!("{}:{} stops without it", need.file, need.line));
    }
    if item.certainty == Certainty::Comment {
        return item
            .required
            .then(|| format!("{example} says it is required"));
    }
    (ask_all && evidence.is_none()).then(|| {
        if item.example.trim().is_empty() {
            format!("blank in {example}")
        } else {
            format!("only a placeholder in {example}")
        }
    })
}

/// The same for a variable that only the code has, first at `place`.
fn unlisted_reason(place: &str, evidence: Option<&Need>, ask_all: bool) -> Option<String> {
    match evidence {
        Some(need) if need.required => {
            Some(format!("{}:{} stops without it", need.file, need.line))
        }
        Some(_) => None,
        None => ask_all.then(|| format!("{place} reads it")),
    }
}

/// The best value for `item`. `required` says whether a guess may be used without asking.
fn propose(
    item: &SchemaItem,
    required: bool,
    sources: &Sources<'_>,
    generate: Generator<'_>,
) -> Result<Option<Proposal>, GenerateError> {
    let found = |value: Zeroizing<String>, source: Source| Proposal {
        value,
        source,
        offer: false,
    };
    let shared = find_value(sources.others, &item.name)
        .filter(|(_, value)| item.validate(value).is_ok())
        .map(|(file, value)| found(value.clone(), Source::File(file.to_owned())));
    // Apps that share the name of a secret share the secret: one signs what another one checks.
    let random = |spec: Generate, prefix: &str| -> Result<Proposal, GenerateError> {
        if let Some(shared) = &shared {
            return Ok(shared.clone());
        }
        let value = with_prefix(prefix, generate(spec)?);
        Ok(found(value, Source::Generated))
    };
    if let Some((file, value)) = find_value(sources.files, &item.name) {
        return Ok(Some(found(value.clone(), Source::File(file.to_owned()))));
    }
    let team = sources.team.and_then(|values| {
        values
            .iter()
            .find(|(name, value)| *name == item.name && !value.is_empty())
    });
    if let Some((_, value)) = team {
        return Ok(Some(found(value.clone(), Source::Team)));
    }
    if item.from_compose.is_some() {
        if let Some(proposal) = from_compose(item, sources) {
            return Ok(Some(proposal));
        }
    }
    if let Some(spec) = item.generate {
        return random(spec, "").map(Some);
    }

    let default = item
        .default_value()
        .filter(|value| item.validate(value).is_ok())
        .map(|value| found(Zeroizing::new(value.to_owned()), Source::Default));
    // Where the example has a value, also `changeme`, the app gets one. A guess for a blank
    // variable could switch something on.
    let placeholder = item.required && !item.example.trim().is_empty();
    let offer = !required && !placeholder && default.is_none();
    // A secret from the example is the same for everybody who can read the repository.
    if let Some(spec) = item.generate_hint {
        return random(spec, "").map(|value| Some(Proposal { offer, ..value }));
    }
    // The app next to it does not use the secret from the example, so this one must not either.
    // Every server has a password of its own.
    let is_password = item.name.ends_with("PASSWORD");
    if default.is_some() && item.sensitive && !is_password {
        if let Some((file, value)) = find_value(sources.private, &item.name) {
            if item.validate(value).is_ok() {
                return Ok(Some(found(value.clone(), Source::File(file.to_owned()))));
            }
        }
    }
    if default.is_some() && !item.default_is_template() {
        return Ok(default);
    }
    let generator = known_generator(item, sources);
    // `${AUTH_SECRET:-secret}` in a compose file is a default that everybody can read, and Compose
    // takes the real value from this file. A database keeps its first password, so that one stays.
    let is_read = sources.compose_reads.contains(&item.name);
    if let Some((spec, prefix)) = generator.filter(|_| is_read && !is_password) {
        return random(spec, prefix).map(|value| Some(Proposal { offer, ..value }));
    }
    if let Some(guess) = from_compose(item, sources) {
        return Ok(Some(Proposal { offer, ..guess }));
    }
    if default.is_some() {
        return Ok(default);
    }
    match generator {
        Some((spec, prefix)) => random(spec, prefix).map(|value| Some(Proposal { offer, ..value })),
        // Another app may well use another value for the same name.
        None => Ok(shared.map(|value| Proposal {
            offer: true,
            ..value
        })),
    }
}

/// A connection value from the first compose file with a service that fits.
fn from_compose(item: &SchemaItem, sources: &Sources<'_>) -> Option<Proposal> {
    let from = item.from_compose.as_deref();
    sources
        .composes
        .iter()
        .find_map(|file| compose::propose(&item.name, &file.services, from))
        .filter(|found| item.validate(&found.value).is_ok())
        .map(|found| Proposal {
            value: Zeroizing::new(found.value),
            source: Source::Compose(found.service),
            offer: false,
        })
}

/// The generator of a well known variable that nobody asked for. A password is chosen by the
/// server, so a random one only works when a compose file passes it on.
fn known_generator(item: &SchemaItem, sources: &Sources<'_>) -> Option<(Generate, &'static str)> {
    if item.name.ends_with("PASSWORD") && !sources.compose_reads.contains(&item.name) {
        return None;
    }
    known_spec(item)
}

/// How to make a well known variable, and the text its value starts with.
fn known_spec(item: &SchemaItem) -> Option<(Generate, &'static str)> {
    let known = known_var(&item.name)?;
    let spec = Generate::parse(known.generate.as_deref()?)?;
    // Laravel only accepts an APP_KEY that starts with `base64:`.
    let prefixed = known
        .format
        .as_deref()
        .is_some_and(|format| format.starts_with("^base64:"));
    Some(if prefixed {
        (spec, "base64:")
    } else {
        (fitting(item, spec), "")
    })
}

/// Where to get a value: the example file's link, else the known variable's documentation.
pub fn docs_for(item: &SchemaItem) -> Option<&str> {
    item.docs
        .as_deref()
        .or_else(|| known_var(&item.name).and_then(|known| known.docs_url.as_deref()))
}

/// Description: the comment above the variable, else the known variable's description.
pub fn description_for(item: &SchemaItem) -> Option<&str> {
    item.description
        .as_deref()
        .or_else(|| known_var(&item.name).map(|known| known.description.as_str()))
}

/// A random value for `item`, ready to write, for a person who asks for one.
pub fn random_value(item: &SchemaItem) -> Result<Zeroizing<String>, GenerateError> {
    let (spec, prefix) = random_for(item);
    Ok(with_prefix(prefix, spec.generate()?))
}

/// Whether a random value can be the right one. Nobody can make up the key of a provider or the
/// address of a database.
pub fn can_be_random(item: &SchemaItem) -> bool {
    item.generate.or(item.generate_hint).is_some()
        || (item.value_type == ValueType::String && !is_handed_out(&item.name))
}

/// Whether a provider gives out the value: it is known and nobody makes it up, or it is one more
/// key of a provider with such a key, as `UPSTASH_VECTOR_REST_TOKEN` is.
fn is_handed_out(name: &str) -> bool {
    let is_key = |name: &str| name.ends_with("_TOKEN") || name.ends_with("_API_KEY");
    if let Some(known) = known_var(name) {
        return known.generate.is_none();
    }
    is_key(name)
        && known_vars().iter().any(|known| {
            known.generate.is_none()
                && is_key(&known.name)
                && service_word(&known.name) == service_word(name)
        })
}

fn random_for(item: &SchemaItem) -> (Generate, &'static str) {
    let wanted = item.generate.or(item.generate_hint);
    wanted
        .map(|spec| (spec, ""))
        .or_else(|| known_spec(item))
        .unwrap_or_else(|| (fitting(item, Generate::Hex(32)), ""))
}

fn with_prefix(prefix: &str, value: String) -> Zeroizing<String> {
    let value = Zeroizing::new(value);
    Zeroizing::new(format!("{prefix}{}", value.as_str()))
}

/// What the comment above the variable asks for: the command in it, else its number of characters.
/// Without either, `spec`.
fn fitting(item: &SchemaItem, spec: Generate) -> Generate {
    let text = item.description.as_deref().unwrap_or_default();
    if let Some(command) = Generate::in_comment(text) {
        return command;
    }
    let Some(found) = LENGTH.as_ref().and_then(|length| length.captures(text)) else {
        return spec;
    };
    let wanted: usize = found[2].parse().unwrap_or_default();
    let has = match spec {
        Generate::Hex(bytes) => bytes * 2,
        Generate::Base64(bytes) => bytes.div_ceil(3) * 4,
        Generate::Uuid => 36,
    };
    let fits = has == wanted || (found.get(1).is_some() && has >= wanted);
    // Less is no secret, and hex digits come in pairs.
    if fits || wanted < MIN_LENGTH || wanted % 2 == 1 {
        return spec;
    }
    Generate::Hex(wanted / 2)
}

/// `at least 32 characters`, `32-char`. The first group says that more is fine.
static LENGTH: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:(at least|min(?:imum)?(?: of)?|>=) ?)?\b([0-9]{2,3})[- ](?:(?:random|hex|alphanumeric) )?char(?:acter)?s?\b")
        .ok()
});

/// Fewest characters of a random secret.
const MIN_LENGTH: usize = 16;

#[cfg(test)]
mod tests {
    use envsift_core::schema;

    use super::*;

    const COMPOSE: &str = "services:\n  db:\n    image: postgres:17\n    environment:\n      \
                           POSTGRES_PASSWORD: app\n      REDIS_PASSWORD: ${REDIS_PASSWORD}\n      \
                           NEXTAUTH_SECRET: mysecret\n      SESSION_SECRET: fixed\n    \
                           ports: ['5433:5432']\n";

    fn fixed(spec: Generate) -> Result<String, GenerateError> {
        Ok(spec.generate_with(|bytes| bytes.fill(1)))
    }

    fn pairs(items: &[(&str, &str)]) -> Values {
        items
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Zeroizing::new((*value).to_owned())))
            .collect()
    }

    /// `NAME=value (source)` for every proposal; an offer has a `?`.
    fn proposals(
        example: &str,
        required: bool,
        files: &[(String, Values)],
        team: &Values,
    ) -> Vec<String> {
        let composes = [ComposeFile {
            name: "compose.yaml".to_owned(),
            services: compose::parse(COMPOSE, &|_: &str| None).unwrap(),
        }];
        let compose_reads = ["REDIS_PASSWORD", "NEXTAUTH_SECRET"].map(str::to_owned);
        let compose_reads = BTreeSet::from(compose_reads);
        let others = [(
            "apps/api/.env".to_owned(),
            pairs(&[
                ("JWT_SECRET", "api-secret"),
                ("PARTNER_ID", "7"),
                ("SIGNING_SECRET", "committed"),
                ("SMTP_PASSWORD", "api-password"),
            ]),
        )];
        let public = [(String::new(), pairs(&[("SIGNING_SECRET", "committed")]))];
        let sources = Sources {
            others: &others,
            private: &without_public(&others, &public),
            files,
            team: Some(team),
            composes: &composes,
            local: &Local::default(),
            compose_reads: &compose_reads,
        };
        schema::parse(example)
            .items
            .iter()
            .map(
                |item| match propose(item, required, &sources, &fixed).unwrap() {
                    Some(proposal) => format!(
                        "{}={} ({}{})",
                        item.name,
                        proposal.value.as_str(),
                        proposal.source.label(),
                        if proposal.offer { "?" } else { "" }
                    ),
                    None => format!("{}: none", item.name),
                },
            )
            .collect()
    }

    fn required(example: &str) -> Vec<String> {
        proposals(example, true, &[], &Vec::new())
    }

    fn optional(example: &str) -> Vec<String> {
        proposals(example, false, &[], &Vec::new())
    }

    #[test]
    fn proposes_from_each_source() {
        let example = "DATABASE_URL=\n# @generate hex:2\nSESSION_SECRET=\nPORT=3000\n\
                       API_KEY=your-key\n# @from compose:db\nPRIMARY=\n";
        assert_eq!(
            required(example),
            [
                "DATABASE_URL=postgres://postgres:app@localhost:5433/postgres (compose:db)",
                "SESSION_SECRET=0101 (generated)",
                "PORT=3000 (default)",
                "API_KEY: none",
                "PRIMARY=postgres://postgres:app@localhost:5433/postgres (compose:db)",
            ]
        );
    }

    #[test]
    fn the_example_beats_a_compose_guess() {
        let example = "DATABASE_URL=postgresql://postgres:@localhost:5450/calendso\n";
        assert_eq!(
            required(example),
            ["DATABASE_URL=postgresql://postgres:@localhost:5450/calendso (default)"]
        );
        // Unless its credentials only show where yours go.
        let template = "DATABASE_URL=postgres://user:password@localhost:5432/mydb\n";
        assert_eq!(
            required(template),
            ["DATABASE_URL=postgres://postgres:app@localhost:5433/postgres (compose:db)"]
        );
        assert_eq!(
            required("INSIGHTS_DATABASE_URL=\n"),
            ["INSIGHTS_DATABASE_URL: none"]
        );
    }

    #[test]
    fn a_default_in_a_compose_file_is_no_secret() {
        let values = required("NEXTAUTH_SECRET=\nSESSION_SECRET=\n");
        assert!(values[0].ends_with("(generated)"), "{}", values[0]);
        // This one is fixed, so the service only works with the same value.
        assert_eq!(values[1], "SESSION_SECRET=fixed (compose:db)");
    }

    #[test]
    fn apps_share_their_secrets() {
        assert_eq!(
            required("JWT_SECRET=\n# @generate hex:2\nSYNC_SECRET=\nPARTNER_ID=\n"),
            [
                "JWT_SECRET=api-secret (file:apps/api/.env)",
                "SYNC_SECRET=0101 (generated)",
                "PARTNER_ID=7 (file:apps/api/.env?)",
            ]
        );
        // Also when the example has one, unless the other app took its own from an example too.
        assert_eq!(
            required("JWT_SECRET=a1b2c3d4\nSIGNING_SECRET=e5f6a7b8\nSMTP_PASSWORD=mail\n"),
            [
                "JWT_SECRET=api-secret (file:apps/api/.env)",
                "SIGNING_SECRET=e5f6a7b8 (default)",
                "SMTP_PASSWORD=mail (default)",
            ]
        );
    }

    #[test]
    fn guesses_are_only_offered_for_optional_variables() {
        let example = "DATABASE_URL=\n# openssl rand -hex 2\nSYNC_SECRET=\nJWT_SECRET=\n";
        let values: Vec<String> = optional(example);
        assert!(
            values.iter().all(|value| value.ends_with("?)")),
            "{values:?}"
        );
        // A hint replaces a secret that everybody can read in the example.
        assert_eq!(
            optional("# openssl rand -hex 2\nSYNC_SECRET=0123abcd\n"),
            ["SYNC_SECRET=0101 (generated)"]
        );
        // A placeholder says that the app gets a value, unless the comment says otherwise.
        assert_eq!(
            optional("# openssl rand -hex 2\nNEXTAUTH_SECRET=secret\n"),
            ["NEXTAUTH_SECRET=0101 (generated)"]
        );
        assert_eq!(
            optional("# Optional. openssl rand -hex 2\nSYNC_SECRET=changeme\n"),
            ["SYNC_SECRET=0101 (generated?)"]
        );
        assert_eq!(
            optional("POSTGRES_PASSWORD=changeme-now\n"),
            ["POSTGRES_PASSWORD=app (compose:db)"]
        );
    }

    #[test]
    fn generated_values_fit_the_variable() {
        let values = required("APP_KEY=\nPOSTGRES_PASSWORD=\nMYSQL_PASSWORD=\nREDIS_PASSWORD=\n");
        assert!(
            values[0].starts_with("APP_KEY=base64:AQEB"),
            "{}",
            values[0]
        );
        assert_eq!(values[1], "POSTGRES_PASSWORD=app (compose:db)");
        assert_eq!(values[2], "MYSQL_PASSWORD: none", "the server decides");
        assert!(values[3].ends_with("(generated)"), "{}", values[3]);
    }

    #[test]
    fn random_secrets_have_the_length_that_the_comment_asks_for() {
        let spec = |comment: &str, name: &str| {
            let schema = schema::parse(&format!("# {comment}\n{name}=\n"));
            random_for(&schema.items[0]).0
        };
        assert_eq!(
            spec("Must be 32 characters long", "ENCRYPTION_KEY"),
            Generate::Hex(16)
        );
        assert_eq!(
            spec("A 64-character key", "ENCRYPTION_KEY"),
            Generate::Hex(32)
        );
        assert_eq!(
            spec("At least 32 characters", "JWT_SECRET"),
            Generate::Base64(32)
        );
        assert_eq!(spec("Minimum of 96 chars", "JWT_SECRET"), Generate::Hex(48));
        assert_eq!(spec("min 10 characters", "APP_TOKEN"), Generate::Hex(32));
        assert_eq!(
            spec("openssl rand -base64 24, 40 characters", "A"),
            Generate::Base64(24)
        );
        assert_eq!(spec("Signs cookies", "APP_TOKEN"), Generate::Hex(32));
    }

    #[test]
    fn a_random_value_is_only_offered_where_it_works() {
        let text = "SESSION_SECRET=\nPAY_TOKEN=\n# @generate hex:8\nRESEND_API_KEY=\n\
                    DATABASE_URL=\nSTRIPE_SECRET_KEY=\n# @type=url\nHOOK_SECRET=\n\
                    UPSTASH_REDIS_REST_TOKEN=\nUPSTASH_VECTOR_REST_TOKEN=\n";
        let items = schema::parse(text).items;
        let fitting = items.iter().filter(|item| can_be_random(item));
        let names: Vec<&str> = fitting.map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["SESSION_SECRET", "PAY_TOKEN", "RESEND_API_KEY"]);
    }

    #[test]
    fn a_random_value_that_a_person_asks_for_is_ready_to_write() {
        let schema = schema::parse("APP_KEY=\nAPP_TOKEN=\n");
        let [key, token] = [0, 1].map(|at| random_value(&schema.items[at]).unwrap());
        assert!(key.starts_with("base64:"), "Laravel needs the prefix");
        assert!(schema.items[0].validate(&key).is_ok());
        assert_eq!(token.len(), 64);
    }

    #[test]
    fn files_and_team_values_win() {
        let files = [("../old/.env".to_owned(), pairs(&[("A_URL", "from-file")]))];
        let team = pairs(&[
            ("A_URL", "from-team"),
            ("DATABASE_URL", "team"),
            ("PORT", ""),
        ]);
        assert_eq!(
            proposals("A_URL=\nDATABASE_URL=\nPORT=3000\n", true, &files, &team),
            [
                "A_URL=from-file (file:../old/.env)",
                "DATABASE_URL=team (team)",
                "PORT=3000 (default)"
            ]
        );
    }

    #[test]
    fn skips_proposals_that_fail_validation() {
        assert_eq!(
            required("# @type=email\nDATABASE_URL=\n# @type=port\nPORT=abc\n"),
            ["DATABASE_URL: none", "PORT: none"]
        );
    }

    fn entry(example: &str, value: &str, source: Source) -> Entry {
        let item = schema::parse(example).items.remove(0);
        Entry {
            item,
            state: State::Ready(String::new()),
            proposal: Some(Proposal {
                value: Zeroizing::new(value.to_owned()),
                source,
                offer: false,
            }),
            is_stand_in: false,
        }
    }

    #[test]
    fn never_shows_a_password() {
        let url = "postgres://app:hunter2@localhost:5433/shop?token=abc";
        for name in ["DATABASE_URL", "DATABASE_DIRECT_URL"] {
            for source in [Source::Default, Source::Compose("db".into())] {
                let entry = entry(&format!("{name}=\n"), url, source);
                assert!(entry.hides_input(), "{name}");
                assert_eq!(
                    entry.shown().as_deref(),
                    Some("postgres://••••@localhost:5433/shop")
                );
            }
        }
        let shown = |example, value, source| entry(example, value, source).shown();
        assert_eq!(
            shown("PORT=\n", "3000", Source::Default).as_deref(),
            Some("3000")
        );
        assert_eq!(shown("PORT=\n", "3000", Source::File("x".into())), None);
        assert_eq!(shown("PORT=\n", "3000", Source::Team), None);
        assert_eq!(shown("API_TOKEN=\n", "abc", Source::Default), None);
        assert_eq!(shown("REDIS_AUTH=\n", "redispw1", Source::Default), None);
        assert_eq!(
            shown("ENABLE_AUTH=\n", "true", Source::Default).as_deref(),
            Some("true")
        );
        let hook = shown(
            "SLACK_WEBHOOK_URL=\n",
            "https://hooks.test/T0/B0",
            Source::Default,
        );
        assert_eq!(hook.as_deref(), Some("https://hooks.test"));
    }

    #[test]
    fn reasons_follow_the_best_evidence() {
        let need = |required| Need {
            variable: "A".into(),
            required,
            required_in_production: required,
            file: "env.ts".into(),
            line: 3,
        };
        let item = |text: &str| schema::parse(text).items.remove(0);
        let why = |text: &str, evidence: Option<&Need>, ask_all| {
            needed(&item(text), evidence, ask_all, ".env.example")
        };
        let (yes, no) = (need(true), need(false));
        assert_eq!(
            why("A=\n", Some(&yes), false).unwrap(),
            "env.ts:3 stops without it"
        );
        assert!(why("# @optional\nA=\n", Some(&yes), true).is_none());
        assert!(
            why("# Optional.\nA=\n", Some(&yes), false).is_some(),
            "code wins"
        );
        assert!(why("# Required.\nA=\n", Some(&no), false).is_some());
        assert!(why("A=\n", None, false).is_none());
        assert!(why("A=\n", None, true).is_some());
        assert!(why("A=\n", Some(&no), true).is_none());
        assert_eq!(why("A=\n", None, true).unwrap(), "blank in .env.example");
        assert_eq!(
            why("A=your-key\n", None, true).unwrap(),
            "only a placeholder in .env.example"
        );
    }

    #[test]
    fn labels_sources() {
        let labels: Vec<String> = [
            Source::File("a".into()),
            Source::Team,
            Source::Compose("db".into()),
            Source::Generated,
            Source::Default,
            Source::Input,
            Source::Current,
        ]
        .iter()
        .map(Source::label)
        .collect();
        assert_eq!(
            labels,
            [
                "file:a",
                "team",
                "compose:db",
                "generated",
                "default",
                "input",
                "current"
            ]
        );
    }
}
