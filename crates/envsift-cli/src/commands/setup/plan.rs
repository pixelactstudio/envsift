//! What `envsift setup` knows before it asks anything.
//!
//! [`collect`] reads the example file, the values that are already there and every source of new
//! ones, and decides for each variable whether it is set, ready to be written, needed from a
//! person, or optional. It prints and writes nothing.
//!
//! A value comes from the first of: `--from` files, team mode, `@from compose:`, `@generate`, a
//! generator named in a comment, the example file, a Compose service that fits the name, and the
//! generator of a well known secret. Guesses are only used for variables the app needs; for
//! optional ones they are offers, because a value can switch a feature on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use envsift_core::compose::{self, COMPOSE_FILES, Service};
use envsift_core::needs::{self, Need};
use envsift_core::rules::{known_var, rules};
use envsift_core::scanner::scan_source;
use envsift_core::schema::{Certainty, Generate, GenerateError, SchemaItem, split_url};
use envsift_core::suggest::suggestions;
use envsift_crypto::dotenv;
use zeroize::Zeroizing;

use super::SetupArgs;
use super::template::{self, Template};
use crate::commands::Context;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::{read_optional, resolve};
use crate::share::team_env;
use crate::ui::Spinner;

/// With at most this many undecided blank variables, `setup` asks for all of them. Larger files
/// list every feature of the app, so it only asks for what something says is needed.
const ASK_ALL_LIMIT: usize = 10;

/// Files that are loaded over `.env` on a developer's machine.
const OVERRIDES: &[&str] = &[".env.development.local", ".env.local", ".env.development"];

type Values = Vec<(String, Zeroizing<String>)>;

/// Where a value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A file passed with `--from`.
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
        self.item.sensitive || self.proposal.as_ref().is_some_and(secret_value)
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
    /// File name, for `docker compose -f`.
    pub name: &'static str,
    /// Its services.
    pub services: Vec<Service>,
}

/// Everything `setup` found out. Holds values, so it is never serialized.
pub struct Plan {
    /// The command that runs this setup again.
    pub command: String,
    /// The example file, for example `.env.example`.
    pub example: String,
    /// The file to write, relative to the project when it is inside.
    pub file: String,
    /// Path of that file.
    pub target: PathBuf,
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
}

/// Everything proposals are made from.
struct Sources<'a> {
    files: &'a [(String, Values)],
    team: Option<&'a Values>,
    composes: &'a [ComposeFile],
    /// Variables the compose files read, such as `POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}`.
    compose_reads: &'a BTreeSet<String>,
}

/// How to make a random value. Tests pass their own.
type Generator<'a> = &'a dyn Fn(Generate) -> Result<String, GenerateError>;

/// Reads the project and decides what to do about every variable.
pub fn collect(ctx: &Context, args: &SetupArgs) -> Result<Plan, CliError> {
    let Template {
        name: example,
        target,
        mut schema,
        mut warnings,
    } = template::load(ctx, args)?;
    if schema.items.is_empty() {
        return Err(CliError::Usage(format!(
            "{example} lists no variables; nothing to set up"
        )));
    }
    let blank = undecided(&schema.items);
    keep_only(&mut schema.items, &args.only)?;

    let current = present(&target)?;
    let mut from = Vec::new();
    for path in &args.from {
        from.push(read_from(ctx, path)?);
    }
    let (composes, compose_reads) = read_composes(ctx, &current, &mut warnings);
    let team = read_team(ctx, args, &mut warnings);
    let sources = Sources {
        files: &from,
        team: team.as_ref(),
        composes: &composes,
        compose_reads: &compose_reads,
    };
    let evidence = read_code(ctx, &schema.items, &current)?;

    let file = template::relative(&ctx.root, &target);
    let mut entries = Vec::with_capacity(schema.items.len());
    for item in schema.items {
        if let Some((holder, value)) = find_value(&current, &item.name) {
            // Only a value in the file itself can be changed here.
            let proposal = (holder == file_name(&target)).then(|| Proposal {
                value: value.clone(),
                source: Source::Current,
                offer: false,
            });
            entries.push(Entry {
                state: State::Set(holder.to_owned()),
                proposal,
                item,
            });
            continue;
        }
        let reason = needed(
            &item,
            evidence.get(&item.name),
            blank <= ASK_ALL_LIMIT,
            &example,
        );
        let proposal = propose(&item, reason.is_some(), &sources, &Generate::generate)
            .map_err(|error| failed("generate", error.to_string()))?;
        let ready = proposal.as_ref().is_some_and(|proposal| !proposal.offer);
        let state = match reason {
            Some(reason) if ready => State::Ready(reason),
            None if ready => State::Ready(format!("{example} has a value for it")),
            Some(reason) => State::Needed(reason),
            None => State::Optional,
        };
        entries.push(Entry {
            item,
            state,
            proposal,
        });
    }
    Ok(Plan {
        command: template::command(ctx, args),
        example,
        file,
        target,
        entries,
        composes,
        warnings,
    })
}

/// Number of blank variables that nothing in the example file decides about.
fn undecided(items: &[SchemaItem]) -> usize {
    items
        .iter()
        .filter(|item| item.certainty == Certainty::Unknown && item.default_value().is_none())
        .count()
}

/// Applies `--only`: names, or patterns with `*`.
fn keep_only(items: &mut Vec<SchemaItem>, only: &[String]) -> Result<(), CliError> {
    if only.is_empty() {
        return Ok(());
    }
    for pattern in only {
        if items.iter().any(|item| matches(pattern, &item.name)) {
            continue;
        }
        let names = items.iter().map(|item| item.name.as_str());
        let close = suggestions(pattern, names, 3);
        let error = CliError::Usage(format!("the example file has no variable {pattern}"));
        return Err(if close.is_empty() {
            error.next_step("`envsift setup --dry-run` lists them")
        } else {
            error.next_step(format!("did you mean `{}`?", close.join("` or `")))
        });
    }
    items.retain(|item| only.iter().any(|pattern| matches(pattern, &item.name)));
    Ok(())
}

/// Whether `name` matches a pattern where `*` stands for any text.
fn matches(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut tail) = name.strip_prefix(start) else {
        return false;
    };
    let mut parts = rest.split('*').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return tail.ends_with(part);
        }
        match tail.split_once(part) {
            Some((_, after)) => tail = after,
            None => return false,
        }
    }
    true
}

/// The values that are there already: the target file, then the files loaded over `.env`.
pub fn present(target: &Path) -> Result<Vec<(String, Values)>, CliError> {
    let name = file_name(target);
    let overrides = OVERRIDES.iter().filter(|_| name == ".env").copied();
    let mut present = Vec::new();
    for name in std::iter::once(name.as_str()).chain(overrides) {
        if let Some(text) = read_optional(&target.with_file_name(name))? {
            let text = Zeroizing::new(text);
            present.push((name.to_owned(), dotenv::to_pairs(dotenv::parse(&text))));
        }
    }
    Ok(present)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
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

/// A file passed with `--from`. Unlike other sources it has to exist.
fn read_from(ctx: &Context, path: &Path) -> Result<(String, Values), CliError> {
    let name = path.display().to_string();
    let text = std::fs::read_to_string(resolve(ctx, path))
        .map(Zeroizing::new)
        .map_err(|error| CliError::io(format!("reading {name}"), error))?;
    Ok((name, dotenv::to_pairs(dotenv::parse(&text))))
}

/// The project's compose files, with `${VAR}` resolved from the shell and the values that are
/// there, and the names of the variables they read.
fn read_composes(
    ctx: &Context,
    current: &[(String, Values)],
    warnings: &mut Vec<String>,
) -> (Vec<ComposeFile>, BTreeSet<String>) {
    let lookup = |name: &str| {
        process_env(name).or_else(|| {
            let (_, value) = find_value(current, name)?;
            Some(value.as_str().to_owned())
        })
    };
    let mut composes = Vec::new();
    let mut reads = BTreeSet::new();
    for name in COMPOSE_FILES.iter().copied() {
        let Ok(Some(text)) = read_optional(&ctx.root.join(name)) else {
            continue;
        };
        reads.extend(
            scan_source(name, &text)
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

/// What the code says about the variables that nobody decided about yet.
fn read_code(
    ctx: &Context,
    items: &[SchemaItem],
    current: &[(String, Values)],
) -> Result<BTreeMap<String, Need>, CliError> {
    let open: BTreeSet<String> = items
        .iter()
        .filter(|item| item.certainty != Certainty::Decorator)
        .filter(|item| find_value(current, &item.name).is_none())
        .map(|item| item.name.clone())
        .collect();
    if open.is_empty() {
        return Ok(BTreeMap::new());
    }
    let _spinner = Spinner::start(ctx.output, "Reading what the code needs");
    needs::find(&ctx.root, &open).map_err(|error| CliError::Usage(error.to_string()))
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
    (ask_all && evidence.is_none()).then(|| format!("blank in {example}"))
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
        let value = Zeroizing::new(generate(spec)?);
        return Ok(Some(found(value, Source::Generated)));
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
        let value = Zeroizing::new(generate(spec)?);
        return Ok(Some(Proposal {
            offer,
            ..found(value, Source::Generated)
        }));
    }
    if default.is_some() && !item.default_is_template() {
        return Ok(default);
    }
    if let Some(guess) = from_compose(item, sources) {
        return Ok(Some(Proposal { offer, ..guess }));
    }
    if default.is_some() {
        return Ok(default);
    }
    let Some((spec, prefix)) = known_generator(item, sources) else {
        return Ok(None);
    };
    let value = Zeroizing::new(format!("{prefix}{}", generate(spec)?));
    Ok(Some(Proposal {
        offer,
        ..found(value, Source::Generated)
    }))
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

/// The generator of a well known variable, and the text its value starts with. A password is
/// chosen by the server, so a random one only works when a compose file passes it on.
fn known_generator(item: &SchemaItem, sources: &Sources<'_>) -> Option<(Generate, &'static str)> {
    let known = known_var(&item.name)?;
    if item.name.ends_with("PASSWORD") && !sources.compose_reads.contains(&item.name) {
        return None;
    }
    let spec = Generate::parse(known.generate.as_deref()?)?;
    // Laravel only accepts an APP_KEY that starts with `base64:`.
    let prefixed = known
        .format
        .as_deref()
        .is_some_and(|format| format.starts_with("^base64:"));
    Some((spec, if prefixed { "base64:" } else { "" }))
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

/// How to make a random value for `item` when a person asks for one.
pub fn random_for(item: &SchemaItem) -> Generate {
    item.generate.or(item.generate_hint).unwrap_or_else(|| {
        known_var(&item.name)
            .and_then(|known| known.generate.as_deref())
            .and_then(Generate::parse)
            .unwrap_or(Generate::Hex(32))
    })
}

#[cfg(test)]
mod tests {
    use envsift_core::schema;

    use super::*;

    const COMPOSE: &str = "services:\n  db:\n    image: postgres:17\n    environment:\n      \
                           POSTGRES_PASSWORD: app\n      REDIS_PASSWORD: ${REDIS_PASSWORD}\n    \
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
            name: "compose.yaml",
            services: compose::parse(COMPOSE, &|_: &str| None).unwrap(),
        }];
        let compose_reads = BTreeSet::from(["REDIS_PASSWORD".to_owned()]);
        let sources = Sources {
            files,
            team: Some(team),
            composes: &composes,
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
    }

    #[test]
    fn matches_patterns() {
        assert!(matches("STRIPE_*", "STRIPE_KEY"));
        assert!(matches("*_URL", "API_URL") && matches("*", "A"));
        assert!(matches("NEXT_*_KEY", "NEXT_PUBLIC_KEY"));
        assert!(!matches("STRIPE", "STRIPE_KEY") && !matches("*_URL", "URL_A"));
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
