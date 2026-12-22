//! Finds env files that code, scripts and compose files load by path.

use std::collections::BTreeMap;

use yaml_rust2::{Yaml, YamlLoader};

use super::{LoadReason, contains, file_name, folder_of, resolve};
use crate::comments::{Syntax, blank_comments};
use crate::compose::{COMPOSE_FILES, interpolate};
use crate::envfiles::is_env_file_name;
use crate::text::is_env_name;

/// Names (without extension) of files that set up an app, and so load its env files. Every name
/// that ends in `config` or `settings` counts too.
const ENTRY_NAMES: &[&str] = &[
    "__init__",
    "app",
    "app.module",
    "application",
    "asgi",
    "boot",
    "bootstrap",
    "db",
    "env",
    "environment",
    "index",
    "instrumentation",
    "load-env",
    "loadEnv",
    "main",
    "manage",
    "server",
    "start",
    "worker",
    "wsgi",
];

/// Words in names of files and scripts that only run in tests.
const TEST_WORDS: &[&str] = &[
    "test",
    "tests",
    "e2e",
    "spec",
    "vitest",
    "jest",
    "playwright",
    "cypress",
];

/// Paths this long, seen from their package, still belong to the setup: `src/config/env.ts`,
/// `src/shop/server/settings.py`.
const MAX_CODE_DEPTH: usize = 4;

/// Commands that run another command with env files: `dotenv -e ../.env -- next dev`.
const WRAPPERS: &[&str] = &["dotenv", "dotenvx", "dotenv-cli", "dotenv-flow", "env-cmd"];

/// First word of the scripts that run or build an app, the usual one first.
const APP_SCRIPTS: &[&str] = &["dev", "start", "serve", "preview", "build"];

/// Tools whose scripts start other packages of the repository.
const RUNNERS: &[&str] = &["turbo", "nx", "lerna", "pnpm", "yarn", "npm", "bun"];

/// An env file an app loads besides those of its framework.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Load {
    /// Path relative to the root.
    pub path: String,
    pub target: Target,
    pub reason: LoadReason,
    /// Whether it wins over the framework's own files.
    pub first: bool,
    /// Whether code of the app names this env file, which is not in the folder of the app. Then
    /// the library that reads it does not look into that folder by itself.
    pub elsewhere: bool,
}

/// Loads by the folder of the package they belong to.
pub(super) type LoadsByFolder = BTreeMap<String, Vec<Load>>;

/// What the path of a [`Load`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// An env file.
    File,
    /// A folder where the framework looks for its env files, instead of or besides the app's.
    Folder { replaces: bool },
    /// A folder; the closest `.env` in it or above it is loaded.
    Upward,
    /// No path: the framework is told not to load env files.
    Nothing,
}

/// What a file says about env files, before it is known which package it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hint {
    base: Base,
    path: String,
    target: Target,
    first: bool,
    service: Option<Service>,
}

/// The compose service a hint is about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Service {
    name: String,
    /// Folder the image is built from, relative to the compose file.
    context: Option<String>,
}

/// Where a relative path starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    /// The folder the app starts in.
    Package,
    /// The folder of the file with the path.
    File,
}

impl Hint {
    fn new((base, path): (Base, String), target: Target) -> Self {
        Self {
            base,
            path,
            target,
            first: false,
            service: None,
        }
    }

    /// The code calls a library that loads the `.env` of the app.
    fn own_file() -> Self {
        Self::new((Base::Package, ".env".to_owned()), Target::File)
    }

    /// The code calls such a library in a way that does not say which file it loads.
    fn unclear() -> Self {
        let folder = (Base::Package, String::new());
        Self::new(folder, Target::Folder { replaces: false })
    }
}

/// Env files that the file at `path` loads. `read` returns its text and is only called for files
/// that may have something to say.
pub(super) fn hints(path: &str, read: impl FnOnce() -> Option<String>) -> Vec<Hint> {
    let Some((name, extension)) = file_name(path).rsplit_once('.') else {
        return Vec::new();
    };
    let is_compose = name.starts_with("compose") || name.starts_with("docker-compose");
    if is_compose && matches!(extension, "yaml" | "yml") {
        return read().map_or_else(Vec::new, |text| compose_hints(&text));
    }
    let is_setup = ["config", "settings"].iter().any(|end| name.ends_with(end));
    if !is_setup && !ENTRY_NAMES.contains(&name) {
        return Vec::new();
    }
    let find = match extension {
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" => js_hints,
        "py" => python_hints,
        "go" => go_hints,
        "rb" | "ru" => ruby_hints,
        _ => return Vec::new(),
    };
    let syntax = if matches!(extension, "py" | "rb" | "ru") {
        Syntax::Hash
    } else {
        Syntax::Slashes
    };
    read().map_or_else(Vec::new, |text| find(&blank_comments(&text, syntax)))
}

fn js_hints(text: &str) -> Vec<Hint> {
    let mut hints = Vec::new();
    if text.contains("dotenv") {
        let first = text.contains("override: true");
        let options = after(text, "path", ':');
        let found = options.flat_map(|rest| paths(rest, text));
        let mut found: Vec<Hint> = found.map(|path| Hint::new(path, Target::File)).collect();
        if text.contains("dotenv/config") || text.contains("dotenvx/config") {
            found.push(Hint::own_file());
        }
        // `import { config as loadEnv } from "dotenv"`
        let alias = text.split_once("config as ");
        let alias = alias.map(|(_, rest)| first_word(rest));
        for function in std::iter::once("config").chain(alias) {
            let calls = after(text, function, '(');
            found.extend(calls.filter_map(|rest| without_path(expression(rest), text)));
        }
        hints.extend(found.into_iter().map(|hint| Hint { first, ..hint }));
    }
    // NestJS
    if after(text, "ignoreEnvFile", ':').any(|rest| rest.starts_with("true")) {
        hints.push(Hint::new((Base::Package, String::new()), Target::Nothing));
    }
    for rest in after(text, "loadEnvFile", '(') {
        let found = paths(rest, text);
        if rest.starts_with(')') {
            hints.push(Hint::own_file());
        } else if found.is_empty() {
            hints.push(Hint::unclear());
        }
        hints.extend(found.into_iter().map(|path| Hint::new(path, Target::File)));
    }
    if text.contains("ConfigModule.forRoot") {
        let mut named = after(text, "envFilePath", ':').peekable();
        if named.peek().is_none() && !text.contains("ignoreEnvFile") {
            hints.push(Hint::own_file());
        } else if named.any(|rest| paths(rest, text).is_empty()) {
            hints.push(Hint::unclear());
        }
    }
    let settings = [
        ("envFilePath", ':', Target::File),
        ("envDir", ':', Target::Folder { replaces: true }),
        ("loadEnvConfig", '(', Target::Folder { replaces: false }),
    ];
    for (word, mark, target) in settings {
        let found = after(text, word, mark).flat_map(|rest| paths(rest, text));
        hints.extend(found.map(|path| Hint::new(path, target)));
    }
    hints
}

/// What dotenv loads with these options for `config(...)` when they do not name a file.
fn without_path(options: &str, text: &str) -> Option<Hint> {
    if options.is_empty() {
        return Some(Hint::own_file());
    }
    let mut named = after(options, "path", ':').peekable();
    if named.peek().is_some() {
        let is_unclear = named.any(|rest| paths(rest, text).is_empty());
        return is_unclear.then(Hint::unclear);
    }
    // `{ path }`, `{ ...options }` and `options`
    let is_open = !options.starts_with('{') || options.contains("path") || options.contains("...");
    Some(if is_open {
        Hint::unclear()
    } else {
        Hint::own_file()
    })
}

/// The name at the start of `text`.
fn first_word(text: &str) -> &str {
    let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    &text[..text.find(|c| !is_part(c)).unwrap_or(text.len())]
}

fn python_hints(text: &str) -> Vec<Hint> {
    let mut hints = Vec::new();
    for rest in after(text, "load_dotenv", '(') {
        let named = rest.strip_prefix("dotenv_path").map(str::trim_start);
        let argument = named
            .and_then(|rest| rest.strip_prefix('='))
            .unwrap_or(rest);
        let found = paths(argument.trim_start(), text);
        if found.is_empty() {
            // Without a path, python-dotenv looks in the folder of the file and above it.
            hints.push(Hint::new((Base::File, String::new()), Target::Upward));
        }
        hints.extend(found.into_iter().map(|path| Hint::new(path, Target::File)));
    }
    for rest in after(text, "read_env", '(') {
        let mut found = paths(rest, text);
        if found.is_empty() {
            found.push((Base::File, ".env".to_owned()));
        }
        hints.extend(found.into_iter().map(|path| Hint::new(path, Target::File)));
    }
    for rest in after(text, "env_file", '=') {
        // pydantic: the last file wins.
        let found = paths(rest, text).into_iter().rev();
        hints.extend(found.map(|path| Hint::new(path, Target::File)));
    }
    hints
}

fn go_hints(text: &str) -> Vec<Hint> {
    let mut hints = Vec::new();
    for function in ["godotenv.Load", "godotenv.Overload"] {
        for rest in after(text, function, '(') {
            let arguments = &rest[..rest.find(')').unwrap_or(rest.len())];
            let mut files = string_literals(arguments);
            if files.is_empty() {
                files.push(".env".to_owned());
            }
            let found = files.into_iter().map(|file| (Base::Package, file));
            hints.extend(found.map(|path| Hint::new(path, Target::File)));
        }
    }
    hints
}

fn ruby_hints(text: &str) -> Vec<Hint> {
    let mut hints = Vec::new();
    if text.contains("dotenv/load") {
        hints.push(Hint::own_file());
    }
    for call in text.split("Dotenv.").skip(1) {
        let function = first_word(call);
        if !matches!(function, "load" | "overload") {
            continue;
        }
        let rest = call[function.len()..].trim_start_matches('!');
        // `Dotenv.load "../.env"` has no brackets.
        let line = rest.lines().next().unwrap_or_default().trim();
        let arguments = if rest.starts_with('(') {
            rest.to_owned()
        } else {
            format!("({line}")
        };
        let mut found = literal_paths(&arguments);
        // `File.expand_path("../.env", __FILE__)` starts at the file and not at its folder.
        let is_from_file = arguments.contains("__FILE__") && !arguments.contains("dirname");
        for (_, path) in found.iter_mut().filter(|_| is_from_file) {
            if path.starts_with("../") {
                path.replace_range(.."../".len(), "");
            }
        }
        if arguments.starts_with("()") || line.is_empty() {
            hints.push(Hint::own_file());
        } else if found.is_empty() {
            hints.push(Hint::unclear());
        }
        hints.extend(found.into_iter().map(|path| Hint::new(path, Target::File)));
    }
    hints
}

fn compose_hints(text: &str) -> Vec<Hint> {
    if !text.contains("env_file") {
        return Vec::new();
    }
    let documents = YamlLoader::load_from_str(text).unwrap_or_default();
    let services = documents
        .first()
        .and_then(|document| document["services"].as_hash());
    let mut hints = Vec::new();
    for (name, service) in services.into_iter().flatten() {
        let build = field(service, "build");
        let context = build.as_str().or_else(|| build["context"].as_str());
        let files = field(service, "env_file");
        let one = std::slice::from_ref(files);
        let files = files.as_vec().map_or(one, Vec::as_slice);
        // The last file wins.
        for file in files.iter().rev() {
            let path = file.as_str().or_else(|| file["path"].as_str());
            let Some(path) = path.and_then(|path| interpolate(path, &|_: &str| None)) else {
                continue;
            };
            hints.push(Hint {
                service: Some(Service {
                    name: name.as_str().unwrap_or_default().to_owned(),
                    context: context.map(str::to_owned),
                }),
                ..Hint::new((Base::File, path), Target::File)
            });
        }
    }
    hints
}

/// A field of a compose service, also when it comes from a merged anchor (`<<: *shared`).
fn field<'a>(service: &'a Yaml, name: &str) -> &'a Yaml {
    let own = &service[name];
    if !own.is_badvalue() {
        return own;
    }
    let merged = &service["<<"];
    let one = std::slice::from_ref(merged);
    let all = merged.as_vec().map_or(one, Vec::as_slice);
    all.iter()
        .map(|shared| &shared[name])
        .find(|value| !value.is_badvalue())
        .unwrap_or(own)
}

/// The loads that code and compose files ask for, by package folder. `dirs` has every package.
pub(super) fn from_code(loaders: &BTreeMap<String, Vec<Hint>>, dirs: &[&str]) -> LoadsByFolder {
    let owner = |path: &str| {
        let above = dirs.iter().copied().filter(|dir| contains(dir, path));
        above.max_by_key(|dir| dir.len()).unwrap_or_default()
    };
    let mut loads = LoadsByFolder::new();
    // `docker-compose.yaml` explains more than the template it was made from.
    let is_variant = |file: &str| {
        let name = file_name(file);
        name.contains("compose") && !COMPOSE_FILES.contains(&name)
    };
    let mut loaders: Vec<(&String, &Vec<Hint>)> = loaders.iter().collect();
    loaders.sort_by_key(|(file, _)| is_variant(file));
    for (file, hints) in loaders {
        let folder = folder_of(file);
        for hint in hints {
            let mut package = owner(file);
            let mut is_app_code = false;
            let reason = if let Some(service) = &hint.service {
                let context = service.context.as_deref();
                let built = context.and_then(|context| resolve(folder, context));
                let built = built.as_deref().filter(|built| !built.is_empty());
                package = dirs
                    .iter()
                    .copied()
                    .find(|dir| Some(*dir) == built)
                    .unwrap_or(package);
                LoadReason::Compose {
                    file: file.clone(),
                    service: service.name.clone(),
                }
            } else {
                let below = file[package.len()..].trim_start_matches('/');
                if below.split('/').count() > MAX_CODE_DEPTH || is_for_tests(below) {
                    continue;
                }
                // `drizzle.config.ts` next to the package.json sets up a tool and not the app.
                is_app_code = below.contains('/') || !below.contains(".config.");
                LoadReason::Code { file: file.clone() }
            };
            let base = match hint.base {
                Base::Package => package,
                Base::File => folder,
            };
            if let Some(path) = resolve(base, &hint.path) {
                let is_env_file = hint.target == Target::File && is_env_file_name(file_name(&path));
                loads.entry(package.to_owned()).or_default().push(Load {
                    elsewhere: is_app_code && is_env_file && !contains(package, &path),
                    path,
                    target: hint.target,
                    reason,
                    first: hint.first,
                });
            }
        }
    }
    loads
}

/// The loads of the scripts in `dir/package.json`. A script sets the variables before the app
/// starts, so its files win. Of an app only the scripts that run it count: `dotenv -e .env --
/// prisma generate` says nothing about what the app itself sees.
pub(super) fn from_scripts(dir: &str, scripts: &[(&str, &str)], is_app: bool) -> Vec<Load> {
    let rank = |name: &str| {
        let word = name.split([':', '-']).next().unwrap_or(name);
        APP_SCRIPTS.iter().position(|known| *known == word)
    };
    let mut scripts: Vec<&(&str, &str)> = scripts
        .iter()
        .filter(|(name, _)| !is_for_tests(name) && (!is_app || rank(name).is_some()))
        .collect();
    scripts.sort_by_key(|(name, _)| rank(name).unwrap_or(APP_SCRIPTS.len()));
    let mut loads: Vec<Load> = Vec::new();
    for (name, command) in scripts {
        for path in files_in_command(command) {
            let Some(path) = resolve(dir, &path) else {
                continue;
            };
            if loads.iter().any(|load| load.path == path) {
                continue;
            }
            loads.push(Load {
                path,
                target: Target::File,
                reason: LoadReason::Script {
                    file: resolve(dir, "package.json").unwrap_or_default(),
                    script: (*name).to_owned(),
                },
                first: true,
                elsewhere: false,
            });
        }
    }
    loads
}

/// The loads of root scripts such as `dotenv -- turbo dev`, which every package gets.
pub(super) fn from_shared_scripts(scripts: &[(&str, &str)]) -> Vec<Load> {
    let shared: Vec<(&str, &str)> = scripts
        .iter()
        .copied()
        .filter(|(_, command)| starts_packages(command))
        .collect();
    from_scripts("", &shared, true)
}

/// Whether a root script starts other packages, for example `turbo run dev`.
pub(super) fn starts_packages(command: &str) -> bool {
    let mut words = command.split_whitespace();
    words.any(|word| RUNNERS.contains(&word))
}

fn is_for_tests(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.split(['/', '.', '-', '_', ':'])
        .any(|word| TEST_WORDS.contains(&word))
}

/// Env files a shell command passes to what it runs, the one that wins first.
fn files_in_command(command: &str) -> Vec<String> {
    let mut words = command
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'']))
        .peekable();
    let mut wrapped = Vec::new();
    let mut native = Vec::new();
    while let Some(word) = words.next() {
        let (flag, value) = match word.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (word, None),
        };
        if matches!(flag, "--env-file" | "--env-file-if-exists") {
            // Node, Bun, tsx and Docker Compose.
            native.extend(value.or_else(|| words.next()).map(str::to_owned));
        } else if word.ends_with("dotenv/config") {
            // `node -r dotenv/config`
            wrapped.push(".env".to_owned());
        } else if flag == "dotenv_config_path" {
            wrapped.pop();
            wrapped.extend(value.map(str::to_owned));
        } else if word
            .rsplit('/')
            .next()
            .is_some_and(|tool| WRAPPERS.contains(&tool))
        {
            let before = wrapped.len();
            words.next_if_eq(&"run");
            while let Some(option) = words.next_if(|word| word.starts_with('-') && *word != "--") {
                let (flag, value) = match option.split_once('=') {
                    Some((flag, value)) => (flag, Some(value)),
                    None => (option, None),
                };
                let value = value.or_else(|| words.next_if(|word| !word.starts_with('-')));
                if matches!(flag, "-e" | "-f" | "--file" | "--env-file") {
                    wrapped.extend(value.map(str::to_owned));
                }
            }
            if wrapped.len() == before {
                wrapped.push(".env".to_owned());
            }
        }
    }
    // Of several `--env-file` the last one wins, but not over what is already set.
    wrapped.extend(native.into_iter().rev());
    wrapped
}

/// What follows `word` and `mark` everywhere in the text: `path: "../.env"` gives `"../.env"...`.
fn after<'a>(text: &'a str, word: &'a str, mark: char) -> impl Iterator<Item = &'a str> {
    text.match_indices(word).filter_map(move |(at, _)| {
        let is_whole = !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let rest = text[at + word.len()..].trim_start().strip_prefix(mark)?;
        is_whole.then(|| rest.trim_start())
    })
}

/// The paths an expression at the start of `rest` stands for. `text` is the whole file, to look
/// up a constant. Expressions that need more than that give nothing.
fn paths(rest: &str, text: &str) -> Vec<(Base, String)> {
    let expression = expression(rest);
    let is_name = !matches!(expression, "true" | "false" | "string" | "undefined");
    if is_env_name(expression) && is_name {
        let definition = after(text, expression, '=')
            .map(self::expression)
            .find(|definition| !is_env_name(definition));
        return definition.map_or_else(Vec::new, literal_paths);
    }
    literal_paths(expression)
}

fn literal_paths(expression: &str) -> Vec<(Base, String)> {
    let list = expression.strip_prefix(['[', '(']);
    if let Some(rest) = list {
        let mut found = Vec::new();
        let mut rest = rest.trim_start();
        loop {
            let item = self::expression(rest);
            found.extend(literal_paths(item));
            let Some(next) = rest[item.len()..].trim_start().strip_prefix(',') else {
                return found;
            };
            rest = next.trim_start();
        }
    }
    let has = |word: &str| expression.contains(word);
    let from_file = [
        "__dirname",
        "__dir__",
        "import.meta",
        "__file__",
        "__FILE__",
        "BASE_DIR",
    ]
    .into_iter()
    .any(has);
    let base = if from_file { Base::File } else { Base::Package };
    // `Path(__file__).parent.parent`; Django's BASE_DIR is the folder above the settings.
    let parents = expression.matches(".parent").count().saturating_sub(1);
    let start = "../".repeat(parents + usize::from(has("BASE_DIR")));
    let literals = string_literals(expression);
    if literals.is_empty() {
        let is_folder = from_file || has("cwd()");
        return is_folder.then_some((base, start)).into_iter().collect();
    }
    if has(" ? ") || has("||") || has("??") {
        let each = literals.into_iter();
        return each.map(|path| (base, format!("{start}{path}"))).collect();
    }
    vec![(base, format!("{start}{}", literals.join("/")))]
}

/// The expression at the start of `text`: up to a `,`, `;`, line end or closing bracket that is
/// not inside brackets or quotes.
fn expression(text: &str) -> &str {
    let mut depth = 0_usize;
    let mut quote = None;
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None, '"' | '\'' | '`') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') if depth > 0 => depth -= 1,
            (None, ')' | ']' | '}') => return text[..at].trim_end(),
            (None, ',' | ';' | '\n') if depth == 0 => return text[..at].trim_end(),
            _ => {}
        }
    }
    text.trim_end()
}

/// The strings in an expression. `${NODE_ENV}` in them counts as development; other
/// placeholders leave the string out.
fn string_literals(expression: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = expression;
    while let Some(open) = rest.find(['"', '\'', '`']) {
        let quote = &rest[open..=open];
        let inner = &rest[open + 1..];
        let Some(close) = inner.find(quote) else {
            break;
        };
        found.extend(fill_in(&inner[..close]));
        rest = &inner[close + 1..];
    }
    found
}

fn fill_in(literal: &str) -> Option<String> {
    let mut filled = String::with_capacity(literal.len());
    let mut rest = literal;
    while let Some(open) = rest.find("${") {
        let close = open + rest[open..].find('}')?;
        if !rest[open..close].contains("NODE_ENV") {
            return None;
        }
        filled.push_str(&rest[..open]);
        filled.push_str("development");
        rest = &rest[close + 1..];
    }
    filled.push_str(rest);
    Some(filled)
}
