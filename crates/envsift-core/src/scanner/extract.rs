//! Extractors that find env var names in one file, per language.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use super::{Usage, UsageContext};
use crate::text::{LineIndex, indent, is_env_name};

use UsageContext::{Build, Client, Config, Server, Unknown};

/// Capturing group that `{name}` stands for in [`PATTERNS`].
const NAME_GROUP: &str = "([A-Za-z_][A-Za-z0-9_]*)";

/// Folders whose JavaScript runs on the server.
const SERVER_DIRECTORIES: &[&str] = &["api", "backend", "functions", "lambda", "server"];

/// File names (before the first dot) whose JavaScript runs on the server.
const SERVER_STEMS: &[&str] = &[
    "+server",
    "_middleware",
    "instrumentation",
    "middleware",
    "route",
    "server",
];

/// Variables Vite always defines; they are not read from env files.
const VITE_BUILTINS: &[&str] = &["BASE_URL", "DEV", "MODE", "PROD", "SSR"];

/// Shell variables that the shell or the OS sets.
const SHELL_BUILTINS: &[&str] = &[
    "BASHPID",
    "BASH_SOURCE",
    "BASH_VERSION",
    "DISPLAY",
    "EDITOR",
    "EUID",
    "FUNCNAME",
    "HOME",
    "HOSTNAME",
    "IFS",
    "LANG",
    "LC_ALL",
    "LINENO",
    "OLDPWD",
    "OPTARG",
    "OPTIND",
    "OSTYPE",
    "PAGER",
    "PATH",
    "PIPESTATUS",
    "PPID",
    "PS1",
    "PS2",
    "PS4",
    "PWD",
    "RANDOM",
    "REPLY",
    "SECONDS",
    "SHELL",
    "TERM",
    "TMPDIR",
    "UID",
    "USER",
];

/// A file kind the scanner reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    JavaScript,
    TypeScript,
    Vue,
    Svelte,
    Astro,
    Python,
    Go,
    Rust,
    Ruby,
    Php,
    Java,
    Kotlin,
    CSharp,
    Elixir,
    Shell,
    Dockerfile,
    Compose,
    GithubActions,
    Kubernetes,
    Toml,
    Vercel,
    Prisma,
}

impl Language {
    /// The language of a file from its path (relative, `/` separators), or `None` when the
    /// scanner does not read that kind of file.
    pub fn detect(path: &str) -> Option<Self> {
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let name = file_name.to_ascii_lowercase();
        let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
        let yaml = matches!(extension, "yml" | "yaml");
        let dockerfile = name.starts_with("dockerfile.") || extension == "dockerfile";
        if dockerfile || matches!(name.as_str(), "dockerfile" | "containerfile") {
            return Some(Self::Dockerfile);
        }
        if yaml && (name.starts_with("docker-compose") || name.starts_with("compose.")) {
            return Some(Self::Compose);
        }
        if yaml && path.contains(".github/workflows/") {
            return Some(Self::GithubActions);
        }
        let language = match name.as_str() {
            "wrangler.toml" | "fly.toml" | "netlify.toml" => Self::Toml,
            "vercel.json" => Self::Vercel,
            _ => match extension {
                "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
                "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
                "vue" => Self::Vue,
                "svelte" => Self::Svelte,
                "astro" => Self::Astro,
                "py" => Self::Python,
                "go" => Self::Go,
                "rs" => Self::Rust,
                "rb" | "rake" => Self::Ruby,
                "php" => Self::Php,
                "java" => Self::Java,
                "kt" | "kts" => Self::Kotlin,
                "cs" => Self::CSharp,
                "ex" | "exs" => Self::Elixir,
                "sh" | "bash" | "zsh" => Self::Shell,
                "yml" | "yaml" => Self::Kubernetes,
                "prisma" => Self::Prisma,
                _ => return None,
            },
        };
        Some(language)
    }

    /// Name used in usages, for example `typescript` or `github-actions`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Vue => "vue",
            Self::Svelte => "svelte",
            Self::Astro => "astro",
            Self::Python => "python",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Ruby => "ruby",
            Self::Php => "php",
            Self::Java => "java",
            Self::Kotlin => "kotlin",
            Self::CSharp => "csharp",
            Self::Elixir => "elixir",
            Self::Shell => "shell",
            Self::Dockerfile => "dockerfile",
            Self::Compose => "compose",
            Self::GithubActions => "github-actions",
            Self::Kubernetes => "kubernetes",
            Self::Toml => "toml",
            Self::Vercel => "vercel",
            Self::Prisma => "prisma",
        }
    }

    fn is_javascript_like(self) -> bool {
        matches!(
            self,
            Self::JavaScript | Self::TypeScript | Self::Vue | Self::Svelte | Self::Astro
        )
    }
}

/// Which extractor a pattern belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    JsServer,
    ImportMeta,
    Destructure,
    SvelteStatic,
    SvelteDynamic,
    CreateEnv,
    Python,
    PydanticClass,
    PydanticField,
    EnvPrefix,
    Alias,
    Go,
    Rust,
    Ruby,
    Php,
    Jvm,
    CSharp,
    Elixir,
    Prisma,
    ShellRef,
    ShellAssign,
    DockerArg,
    DockerEnv,
    DockerEnvPair,
    DollarRef,
    ComposeRef,
    ActionsRef,
    KubernetesName,
    TomlKey,
    TomlInline,
}

/// `(group, pattern, context)`. `{name}` is replaced by [`NAME_GROUP`]. The first group that
/// matched is the variable name, except for the groups that extractors handle by hand.
const PATTERNS: &[(Group, &str, UsageContext)] = &[
    (Group::JsServer, r"\bprocess\.env\.{name}", Server),
    (
        Group::JsServer,
        r#"\bprocess\.env\[\s*["'`]{name}["'`]\s*\]"#,
        Server,
    ),
    (Group::JsServer, r"\bBun\.env\.{name}", Server),
    (
        Group::JsServer,
        r#"\bBun\.env\[\s*["'`]{name}["'`]\s*\]"#,
        Server,
    ),
    (
        Group::JsServer,
        r#"\bDeno\.env\.get\(\s*["'`]{name}["'`]"#,
        Server,
    ),
    (Group::ImportMeta, r"\bimport\.meta\.env\.{name}", Client),
    (
        Group::ImportMeta,
        r#"\bimport\.meta\.env\[\s*["'`]{name}["'`]\s*\]"#,
        Client,
    ),
    (
        Group::Destructure,
        r"\b(?:const|let|var)\s*\{([^}]*)\}\s*=\s*(process\.env|import\.meta\.env|Bun\.env)\b",
        Unknown,
    ),
    (
        Group::SvelteStatic,
        r#"import\s*\{([^}]*)\}\s*from\s*["']\$env/static/(private|public)["']"#,
        Unknown,
    ),
    (Group::SvelteDynamic, r"\benv\.{name}", Unknown),
    (Group::CreateEnv, r"\bcreateEnv\s*\(", Unknown),
    (
        Group::Python,
        r#"\b(?:os\.)?environ\[\s*["']{name}["']\s*\]"#,
        Server,
    ),
    (
        Group::Python,
        r#"\b(?:os\.)?environ\.(?:get|setdefault|pop)\(\s*["']{name}["']"#,
        Server,
    ),
    (
        Group::Python,
        r#"\b(?:os\.)?getenv\(\s*["']{name}["']"#,
        Server,
    ),
    (
        Group::Python,
        r#"\benv(?:\.[a-z_]+)?\(\s*["']{name}["']"#,
        Server,
    ),
    (
        Group::PydanticClass,
        r"^class\s+\w+\s*\([^)]*\bBaseSettings\b[^)]*\)\s*:",
        Unknown,
    ),
    (Group::PydanticField, r"^{name}\s*:", Unknown),
    (
        Group::EnvPrefix,
        r#"\benv_prefix\s*=\s*["']([^"']*)["']"#,
        Unknown,
    ),
    (
        Group::Alias,
        r#"\b(?:validation_)?alias\s*=\s*["']{name}["']"#,
        Server,
    ),
    (
        Group::Go,
        r#"\bos\.(?:Getenv|LookupEnv)\(\s*"{name}""#,
        Server,
    ),
    (Group::Rust, r#"\benv::var(?:_os)?\(\s*"{name}""#, Server),
    (Group::Rust, r#"\b(?:option_)?env!\(\s*"{name}""#, Build),
    (Group::Ruby, r#"\bENV\[\s*["']{name}["']\s*\]"#, Server),
    (
        Group::Ruby,
        r#"\bENV\.(?:fetch|key\?)\(?\s*["']{name}["']"#,
        Server,
    ),
    (Group::Php, r#"\b(?:env|getenv)\(\s*["']{name}["']"#, Server),
    (Group::Php, r#"\$_ENV\[\s*["']{name}["']\s*\]"#, Server),
    (Group::Jvm, r#"\bSystem\.getenv\(\s*"{name}""#, Server),
    (
        Group::CSharp,
        r#"\bEnvironment\.GetEnvironmentVariable\(\s*"{name}""#,
        Server,
    ),
    (
        Group::Elixir,
        r#"\bSystem\.(?:get_env|fetch_env!?)\(\s*"{name}""#,
        Server,
    ),
    (Group::Prisma, r#"\benv\(\s*"{name}"\s*\)"#, Config),
    (Group::ShellRef, r"\$\{?{name}", Unknown),
    (
        Group::ShellAssign,
        r"(?m)^\s*(?:export\s+|local\s+|readonly\s+|declare\s+(?:-\w+\s+)?)?{name}=",
        Unknown,
    ),
    (
        Group::ShellAssign,
        r"\b(?:for|read(?:\s+-\w+)*)\s+{name}",
        Unknown,
    ),
    (Group::DockerArg, r"(?im)^\s*ARG\s+{name}", Build),
    (Group::DockerEnv, r"(?im)^\s*ENV\s+(.*)$", Config),
    (Group::DockerEnvPair, r"(?:^|\s){name}=", Config),
    (Group::DollarRef, r"\$\{?{name}", Build),
    (Group::ComposeRef, r"\$\$|\$\{{name}|\${name}", Config),
    (
        Group::ActionsRef,
        r"\$\{\{\s*(?:secrets|vars|env)\.{name}",
        Build,
    ),
    (
        Group::KubernetesName,
        r#"^\s*-\s*name:\s*["']?{name}"#,
        Config,
    ),
    (Group::TomlKey, r#"^\s*["']?{name}["']?\s*="#, Config),
    (
        Group::TomlInline,
        r"^\s*(?:vars|env|environment)\s*=\s*\{(.*)\}",
        Config,
    ),
];

struct Compiled {
    group: Group,
    regex: Regex,
    context: UsageContext,
}

static COMPILED: LazyLock<Vec<Compiled>> = LazyLock::new(|| {
    PATTERNS
        .iter()
        .map(|&(group, pattern, context)| Compiled {
            group,
            regex: compile(pattern),
            context,
        })
        .collect()
});

#[allow(clippy::expect_used)]
fn compile(pattern: &str) -> Regex {
    // Every pattern is a constant above and `every_pattern_compiles` covers all of them.
    let pattern = pattern.replace("{name}", NAME_GROUP);
    Regex::new(&pattern).expect("scanner patterns are valid")
}

fn patterns(group: Group) -> impl Iterator<Item = &'static Compiled> {
    COMPILED
        .iter()
        .filter(move |compiled| compiled.group == group)
}

/// A mention before it gets a line number.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    name: String,
    offset: usize,
    context: UsageContext,
}

impl Hit {
    fn new(name: &str, offset: usize, context: UsageContext) -> Self {
        Self {
            name: name.to_owned(),
            offset,
            context,
        }
    }
}

/// Every variable mentioned in `text`.
pub(super) fn extract(language: Language, path: &str, text: &str) -> Vec<Usage> {
    let mut hits = Vec::new();
    match language {
        Language::JavaScript
        | Language::TypeScript
        | Language::Vue
        | Language::Svelte
        | Language::Astro => javascript(text, &mut hits),
        Language::Python => {
            apply(Group::Python, text, &mut hits);
            pydantic(text, &mut hits);
        }
        Language::Go => apply(Group::Go, text, &mut hits),
        Language::Rust => apply(Group::Rust, text, &mut hits),
        Language::Ruby => apply(Group::Ruby, text, &mut hits),
        Language::Php => apply(Group::Php, text, &mut hits),
        Language::Java | Language::Kotlin => apply(Group::Jvm, text, &mut hits),
        Language::CSharp => apply(Group::CSharp, text, &mut hits),
        Language::Elixir => apply(Group::Elixir, text, &mut hits),
        Language::Prisma => apply(Group::Prisma, text, &mut hits),
        Language::Shell => shell(text, &mut hits),
        Language::Dockerfile => dockerfile(text, &mut hits),
        Language::Compose => compose(text, &mut hits),
        Language::GithubActions => github_actions(text, &mut hits),
        Language::Kubernetes => kubernetes(text, &mut hits),
        Language::Toml => toml(text, &mut hits),
        Language::Vercel => vercel(text, &mut hits),
    }
    if let Some(context) = file_context(language, path, text) {
        for hit in &mut hits {
            hit.context = context;
        }
    }
    finish(language, path, text, hits)
}

fn finish(language: Language, path: &str, text: &str, mut hits: Vec<Hit>) -> Vec<Usage> {
    hits.sort_by_key(|hit| hit.offset);
    let lines = LineIndex::new(text);
    let mut seen = HashSet::new();
    let mut usages = Vec::new();
    for hit in hits {
        let line = lines.line(hit.offset);
        if is_env_name(&hit.name) && seen.insert((hit.name.clone(), line)) {
            usages.push(Usage {
                variable: hit.name,
                file: path.to_owned(),
                line,
                language: language.as_str().to_owned(),
                context: hit.context,
            });
        }
    }
    usages
}

/// Runs every pattern of a group; the first group that matched is the name.
fn apply(group: Group, text: &str, hits: &mut Vec<Hit>) {
    for compiled in patterns(group) {
        for captures in compiled.regex.captures_iter(text) {
            if let Some(name) = captures.iter().skip(1).flatten().next() {
                hits.push(Hit::new(name.as_str(), name.start(), compiled.context));
            }
        }
    }
}

/// Context that every mention in a file shares, when the file decides it.
fn file_context(language: Language, path: &str, text: &str) -> Option<UsageContext> {
    let lower = path.to_ascii_lowercase();
    if language.is_javascript_like() {
        return javascript_context(language, &lower, text);
    }
    let config_dir = lower.starts_with("config/") || lower.contains("/config/");
    let configurable = matches!(language, Language::Ruby | Language::Php | Language::Elixir);
    (configurable && config_dir).then_some(Config)
}

fn javascript_context(language: Language, path: &str, text: &str) -> Option<UsageContext> {
    let (directories, file_name) = path.rsplit_once('/').unwrap_or(("", path));
    let stem = file_name.split('.').next().unwrap_or_default();
    if file_name.contains(".config.") {
        return Some(Build);
    }
    if has_use_client(text) {
        return Some(Client);
    }
    let server_directory = directories
        .split('/')
        .any(|directory| SERVER_DIRECTORIES.contains(&directory));
    let server_file = file_name.contains(".server.") || SERVER_STEMS.contains(&stem);
    if server_directory || server_file {
        return Some(Server);
    }
    match language {
        Language::Vue | Language::Svelte => Some(Client),
        Language::Astro => Some(Server),
        _ => None,
    }
}

/// Whether the first statement of a file is the `"use client"` directive.
fn has_use_client(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(['/', '*']))
        .is_some_and(|line| {
            let directive = line.trim_end_matches(';').trim_end();
            directive == "\"use client\"" || directive == "'use client'"
        })
}

fn javascript(text: &str, hits: &mut Vec<Hit>) {
    apply(Group::JsServer, text, hits);
    let mut meta = Vec::new();
    apply(Group::ImportMeta, text, &mut meta);
    meta.retain(|hit| !VITE_BUILTINS.contains(&hit.name.as_str()));
    hits.extend(meta);

    for compiled in patterns(Group::Destructure) {
        for captures in compiled.regex.captures_iter(text) {
            let (Some(body), Some(source)) = (captures.get(1), captures.get(2)) else {
                continue;
            };
            let meta = source.as_str().starts_with("import");
            let context = if meta { Client } else { Server };
            for (name, offset) in list_items(body.as_str(), body.start()) {
                if !(meta && VITE_BUILTINS.contains(&name)) {
                    hits.push(Hit::new(name, offset, context));
                }
            }
        }
    }

    sveltekit(text, hits);

    let mut t3 = Vec::new();
    let runtime_blocks = t3_env(text, &mut t3);
    hits.retain(|hit| {
        !runtime_blocks
            .iter()
            .any(|&(open, close)| open < hit.offset && hit.offset < close)
    });
    hits.extend(t3);
}

/// Names in `{ A, B: alias, C = "default", ...rest }` or `{ A as a, B }`.
fn list_items(body: &str, body_start: usize) -> Vec<(&str, usize)> {
    let mut items = Vec::new();
    let mut offset = body_start;
    for item in body.split(',') {
        let key = item.split([':', '=']).next().unwrap_or_default();
        let key = key.split(" as ").next().unwrap_or_default();
        let leading = key.len() - key.trim_start().len();
        let name = key.trim().trim_matches(['"', '\'']);
        if !name.is_empty() && !name.starts_with("...") {
            items.push((name, offset + leading));
        }
        offset += item.len() + 1;
    }
    items
}

/// SvelteKit `$env/static/*` imports and `$env/dynamic/*` reads.
fn sveltekit(text: &str, hits: &mut Vec<Hit>) {
    for compiled in patterns(Group::SvelteStatic) {
        for captures in compiled.regex.captures_iter(text) {
            let (Some(body), Some(kind)) = (captures.get(1), captures.get(2)) else {
                continue;
            };
            let context = if kind.as_str() == "private" {
                Server
            } else {
                Client
            };
            for (name, offset) in list_items(body.as_str(), body.start()) {
                hits.push(Hit::new(name, offset, context));
            }
        }
    }
    let context = if text.contains("$env/dynamic/private") {
        Server
    } else if text.contains("$env/dynamic/public") {
        Client
    } else {
        return;
    };
    let mut dynamic = Vec::new();
    apply(Group::SvelteDynamic, text, &mut dynamic);
    hits.extend(dynamic.into_iter().map(|hit| Hit { context, ..hit }));
}

/// Keys of t3-env `createEnv({ server, client, shared })`. Returns the `runtimeEnv` blocks,
/// whose `process.env` reads only repeat those keys.
fn t3_env(text: &str, hits: &mut Vec<Hit>) -> Vec<(usize, usize)> {
    let mut runtime_blocks = Vec::new();
    for compiled in patterns(Group::CreateEnv) {
        for call in compiled.regex.find_iter(text) {
            let Some(at) = text[call.end()..].find('{') else {
                continue;
            };
            let open = call.end() + at;
            let Some(close) = matching_close(text, open) else {
                continue;
            };
            for (section, offset) in top_level_keys(text, open, close) {
                let after_key = offset + section.len();
                let Some(at) = text[after_key..close].find('{') else {
                    continue;
                };
                let block_open = after_key + at;
                if text[after_key..block_open].trim() != ":" {
                    continue;
                }
                let Some(block_close) = matching_close(text, block_open) else {
                    continue;
                };
                let context = match section.as_str() {
                    "server" => Server,
                    "client" | "shared" => Client,
                    "runtimeEnv" | "experimental__runtimeEnv" => {
                        runtime_blocks.push((block_open, block_close));
                        continue;
                    }
                    _ => continue,
                };
                for (name, key_offset) in top_level_keys(text, block_open, block_close) {
                    hits.push(Hit::new(&name, key_offset, context));
                }
            }
        }
    }
    runtime_blocks
}

/// End of the string literal that starts at `open` (exclusive).
fn string_end(bytes: &[u8], open: usize) -> usize {
    let quote = bytes[open];
    let mut index = open + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            byte if byte == quote => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

/// End of the comment that starts at `index`, if one does.
fn comment_end(text: &str, index: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(index) != Some(&b'/') {
        return None;
    }
    let rest = &text[index..];
    match bytes.get(index + 1) {
        Some(b'/') => Some(rest.find('\n').map_or(text.len(), |at| index + at)),
        Some(b'*') => {
            let close = rest[2..].find("*/");
            Some(close.map_or(text.len(), |at| index + at + 4))
        }
        _ => None,
    }
}

/// Index of the bracket that closes the one at `open`.
fn matching_close(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut index = open;
    while index < bytes.len() {
        if let Some(end) = comment_end(text, index) {
            index = end;
            continue;
        }
        match bytes[index] {
            b'"' | b'\'' | b'`' => {
                index = string_end(bytes, index);
                continue;
            }
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// Keys of the object literal between `open` and `close`, with the offset of each name.
fn top_level_keys(text: &str, open: usize, close: usize) -> Vec<(String, usize)> {
    let bytes = text.as_bytes();
    let mut keys = Vec::new();
    let mut depth = 0_usize;
    let mut expect_key = true;
    let mut index = open + 1;
    while index < close {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if let Some(end) = comment_end(text, index) {
            index = end;
            continue;
        }
        if depth == 0 && expect_key {
            expect_key = false;
            if let Some((name, start, end)) = object_key(text, index) {
                keys.push((name, start));
                index = end;
                continue;
            }
        }
        match byte {
            b'"' | b'\'' | b'`' => {
                index = string_end(bytes, index);
                continue;
            }
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => expect_key = true,
            _ => {}
        }
        index += 1;
    }
    keys
}

/// The object key at `start`: `(name, name offset, end of the key)`.
fn object_key(text: &str, start: usize) -> Option<(String, usize, usize)> {
    let bytes = text.as_bytes();
    let (name_start, name_end, end) = if let quote @ (b'"' | b'\'') = bytes[start] {
        let close = start + 1 + text[start + 1..].find(char::from(quote))?;
        (start + 1, close, close + 1)
    } else {
        let length = text[start..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        (start, start + length, start + length)
    };
    let name = &text[name_start..name_end];
    let rest = text[end..].trim_start();
    let follows = rest.starts_with([':', ',', '}']) || rest.is_empty();
    if !(is_env_name(name) && follows) {
        return None;
    }
    Some((name.to_owned(), name_start, end))
}

/// Lines with the byte offset where each starts, without line endings.
fn lines_with_offsets(text: &str) -> Vec<(usize, &str)> {
    let mut offset = 0;
    text.split_inclusive('\n')
        .map(|line| {
            let start = offset;
            offset += line.len();
            (start, line.trim_end_matches(['\n', '\r']))
        })
        .collect()
}

/// Index of the first line after the block that `lines[start]` opens.
fn block_end(lines: &[(usize, &str)], start: usize, base_indent: usize) -> usize {
    for (index, (_, line)) in lines.iter().enumerate().skip(start + 1) {
        if !line.trim().is_empty() && indent(line) <= base_indent {
            return index;
        }
    }
    lines.len()
}

/// Whether any pattern of a group matches.
fn group_matches(group: Group, text: &str) -> bool {
    patterns(group).any(|compiled| compiled.regex.is_match(text))
}

/// Fields of pydantic `BaseSettings` classes, upper-cased with `env_prefix`, or their alias.
fn pydantic(text: &str, hits: &mut Vec<Hit>) {
    let lines = lines_with_offsets(text);
    let mut index = 0;
    while index < lines.len() {
        let (_, line) = lines[index];
        if !group_matches(Group::PydanticClass, line) {
            index += 1;
            continue;
        }
        let end = block_end(&lines, index, indent(line));
        let body = &lines[index + 1..end];
        settings_fields(body, hits);
        index = end;
    }
}

fn settings_fields(body: &[(usize, &str)], hits: &mut Vec<Hit>) {
    let prefix = body
        .iter()
        .find_map(|(_, line)| first_capture(Group::EnvPrefix, line))
        .map_or("", |prefix| prefix.0);
    let field_indent = body
        .iter()
        .find(|(_, line)| !line.trim().is_empty())
        .map_or(0, |(_, line)| indent(line));
    for &(offset, line) in body {
        if indent(line) != field_indent {
            continue;
        }
        let trimmed = line.trim_start();
        let Some((field, _)) = first_capture(Group::PydanticField, trimmed) else {
            continue;
        };
        if field.starts_with('_') || field.starts_with("model_") {
            continue;
        }
        if let Some((alias, at)) = first_capture(Group::Alias, line) {
            hits.push(Hit::new(alias, offset + at, Server));
        } else {
            let name = format!("{prefix}{field}").to_ascii_uppercase();
            hits.push(Hit::new(&name, offset + field_indent, Server));
        }
    }
}

/// The first capture of the first pattern in a group that matches: `(text, offset)`.
fn first_capture(group: Group, text: &str) -> Option<(&str, usize)> {
    patterns(group).find_map(|compiled| {
        let found = compiled.regex.captures(text)?.get(1)?;
        Some((found.as_str(), found.start()))
    })
}

fn is_upper_name(name: &str) -> bool {
    name.bytes()
        .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
}

/// Upper-case `$VAR` reads that the script does not assign itself.
fn shell(text: &str, hits: &mut Vec<Hit>) {
    let mut assigned = Vec::new();
    apply(Group::ShellAssign, text, &mut assigned);
    let assigned: HashSet<String> = assigned.into_iter().map(|hit| hit.name).collect();
    let mut references = Vec::new();
    apply(Group::ShellRef, text, &mut references);
    hits.extend(references.into_iter().filter(|hit| {
        is_upper_name(&hit.name)
            && !assigned.contains(&hit.name)
            && !SHELL_BUILTINS.contains(&hit.name.as_str())
    }));
}

/// `ARG` (build), `ENV` keys (config) and references to anything not declared in the file.
fn dockerfile(text: &str, hits: &mut Vec<Hit>) {
    let mut declared = Vec::new();
    apply(Group::DockerArg, text, &mut declared);
    for compiled in patterns(Group::DockerEnv) {
        for captures in compiled.regex.captures_iter(text) {
            let Some(body) = captures.get(1) else {
                continue;
            };
            let mut pairs = Vec::new();
            apply(Group::DockerEnvPair, body.as_str(), &mut pairs);
            let legacy = body.as_str().split_whitespace().next().unwrap_or_default();
            if pairs.is_empty() && !legacy.contains('=') {
                pairs.push(Hit::new(legacy, 0, Config));
            }
            for pair in pairs {
                let offset = body.start() + pair.offset;
                declared.push(Hit { offset, ..pair });
            }
        }
    }
    let names: HashSet<String> = declared.iter().map(|hit| hit.name.clone()).collect();
    let mut references = Vec::new();
    apply(Group::DollarRef, text, &mut references);
    let undeclared = |name: &str| is_upper_name(name) && !names.contains(name);
    references.retain(|hit| undeclared(&hit.name));
    hits.extend(declared);
    hits.extend(references);
}

/// Top-level lines of every YAML block opened by `key:`, including list items written at
/// the key's indent.
fn yaml_block_lines<'a>(lines: &[(usize, &'a str)], key: &str) -> Vec<(usize, &'a str)> {
    let header = format!("{key}:");
    let mut found = Vec::new();
    for (index, (_, line)) in lines.iter().enumerate() {
        let content = line.split(" #").next().unwrap_or_default().trim();
        let content = content.strip_prefix("- ").unwrap_or(content);
        if content != header {
            continue;
        }
        let base = indent(line);
        let mut item_indent = None;
        for &(offset, body_line) in &lines[index + 1..] {
            let trimmed = body_line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let body_indent = indent(body_line);
            let list_item = body_indent == base && trimmed.starts_with("- ");
            if body_indent <= base && !list_item {
                break;
            }
            if *item_indent.get_or_insert(body_indent) == body_indent {
                found.push((offset, body_line));
            }
        }
    }
    found
}

/// The variable in `- NAME=value`, `- NAME` or `NAME: value`, with its offset in the line.
fn yaml_item_name(line: &str) -> Option<(&str, usize)> {
    let trimmed = line.trim_start();
    let item = trimmed.strip_prefix("- ").map_or(trimmed, str::trim_start);
    let unquoted = item.trim_start_matches(['"', '\'']);
    let length = unquoted
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    let name = &unquoted[..length];
    let rest = unquoted[length..].trim_start_matches(['"', '\'']);
    let follows = rest.is_empty() || rest.starts_with(['=', ':']);
    let offset = line.len() - unquoted.len();
    (is_env_name(name) && follows).then_some((name, offset))
}

fn yaml_block_names(text: &str, key: &str, context: UsageContext, hits: &mut Vec<Hit>) {
    let lines = lines_with_offsets(text);
    for (offset, line) in yaml_block_lines(&lines, key) {
        if let Some((name, at)) = yaml_item_name(line) {
            hits.push(Hit::new(name, offset + at, context));
        }
    }
}

/// Docker Compose `${VAR}` interpolation and `environment:` keys.
fn compose(text: &str, hits: &mut Vec<Hit>) {
    apply(Group::ComposeRef, text, hits);
    yaml_block_names(text, "environment", Config, hits);
}

/// GitHub Actions `secrets.X`, `vars.X`, `env.X` and `env:` keys.
fn github_actions(text: &str, hits: &mut Vec<Hit>) {
    let mut found = Vec::new();
    apply(Group::ActionsRef, text, &mut found);
    yaml_block_names(text, "env", Build, &mut found);
    hits.extend(found.into_iter().filter(|hit| hit.name != "GITHUB_TOKEN"));
}

/// Kubernetes `env: - name: X`.
fn kubernetes(text: &str, hits: &mut Vec<Hit>) {
    if !(text.contains("apiVersion:") && text.contains("kind:")) {
        return;
    }
    let lines = lines_with_offsets(text);
    for (offset, line) in yaml_block_lines(&lines, "env") {
        if let Some((name, at)) = first_capture(Group::KubernetesName, line) {
            hits.push(Hit::new(name, offset + at, Config));
        }
    }
}

/// wrangler `[vars]`, fly `[env]`, netlify `[build.environment]` and inline tables.
fn toml(text: &str, hits: &mut Vec<Hit>) {
    let mut in_env_table = false;
    for (offset, line) in lines_with_offsets(text) {
        let trimmed = line.trim();
        if let Some(header) = trimmed.strip_prefix('[') {
            let table = header.trim_start_matches('[');
            let table = table.split(']').next().unwrap_or_default().trim();
            let last = table.rsplit('.').next().unwrap_or_default().trim();
            in_env_table = matches!(last, "vars" | "env" | "environment");
            continue;
        }
        if let Some((body, at)) = first_capture(Group::TomlInline, line) {
            let mut pair_at = 0;
            for pair in body.split(',') {
                if let Some((name, key_at)) = first_capture(Group::TomlKey, pair) {
                    hits.push(Hit::new(name, offset + at + pair_at + key_at, Config));
                }
                pair_at += pair.len() + 1;
            }
            continue;
        }
        let key = first_capture(Group::TomlKey, line).filter(|_| in_env_table);
        if let Some((name, at)) = key {
            hits.push(Hit::new(name, offset + at, Config));
        }
    }
}

/// Keys of `env` and `build.env` in `vercel.json`.
fn vercel(text: &str, hits: &mut Vec<Hit>) {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    let build_env = json.get("build").and_then(|build| build.get("env"));
    let objects = [json.get("env"), build_env];
    for value in objects.into_iter().flatten() {
        let Some(object) = value.as_object() else {
            continue;
        };
        for key in object.keys() {
            let quoted = format!("\"{key}\"");
            let offset = text.find(&quoted).map_or(0, |at| at + 1);
            hits.push(Hit::new(key, offset, Config));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str, text: &str) -> Vec<(String, usize, UsageContext)> {
        let language = Language::detect(path).unwrap();
        extract(language, path, text)
            .into_iter()
            .map(|usage| (usage.variable, usage.line, usage.context))
            .collect()
    }

    fn owned(expected: &[(&str, usize, UsageContext)]) -> Vec<(String, usize, UsageContext)> {
        expected
            .iter()
            .map(|&(name, line, context)| (name.to_owned(), line, context))
            .collect()
    }

    fn names(path: &str, text: &str) -> Vec<String> {
        found(path, text)
            .into_iter()
            .map(|(name, ..)| name)
            .collect()
    }

    #[test]
    fn every_pattern_compiles() {
        assert_eq!(COMPILED.len(), PATTERNS.len());
    }

    #[test]
    fn detects_languages() {
        let cases = [
            ("src/app.tsx", Some(Language::TypeScript)),
            ("lib/index.MJS", Some(Language::JavaScript)),
            ("Dockerfile", Some(Language::Dockerfile)),
            ("docker/api.Dockerfile", Some(Language::Dockerfile)),
            ("docker-compose.override.yml", Some(Language::Compose)),
            ("compose.yaml", Some(Language::Compose)),
            (".github/workflows/ci.yml", Some(Language::GithubActions)),
            ("k8s/deploy.yaml", Some(Language::Kubernetes)),
            ("wrangler.toml", Some(Language::Toml)),
            ("Cargo.toml", None),
            ("vercel.json", Some(Language::Vercel)),
            ("package.json", None),
            (".env", None),
            ("README.md", None),
            ("prisma/schema.prisma", Some(Language::Prisma)),
        ];
        for (path, expected) in cases {
            assert_eq!(Language::detect(path), expected, "{path}");
        }
        assert_eq!(Language::GithubActions.as_str(), "github-actions");
    }

    #[test]
    fn finds_javascript_reads() {
        let text = [
            "const a = process.env.API_KEY;",
            "const b = process.env['DB_URL'] ?? Bun.env.BUN_VAR;",
            "const c = Deno.env.get(\"DENO_VAR\");",
            "const { PORT, HOST: host = 'x', ...rest } = process.env;",
            "const mode = import.meta.env.MODE + import.meta.env.VITE_API;",
        ]
        .join("\n");
        let all = found("src/lib/config.ts", &text);
        let expected = [
            ("API_KEY", 1, Server),
            ("BUN_VAR", 2, Server),
            ("DB_URL", 2, Server),
            ("DENO_VAR", 3, Server),
            ("HOST", 4, Server),
            ("PORT", 4, Server),
            ("VITE_API", 5, Client),
        ];
        let mut sorted = all.clone();
        sorted.sort();
        assert_eq!(sorted, owned(&expected));
    }

    #[test]
    fn files_decide_the_context() {
        let client = found("app/page.tsx", "// note\n\"use client\";\nprocess.env.A\n");
        assert_eq!(client, [("A".to_owned(), 3, Client)]);
        let route = found("app/api/pay/route.ts", "import.meta.env.B");
        assert_eq!(route[0].2, Server);
        let config = found("next.config.mjs", "process.env.C");
        assert_eq!(config[0].2, Build);
        let vue = found("src/App.vue", "process.env.D");
        assert_eq!(vue[0].2, Client);
        let laravel = found("config/app.php", "env('APP_KEY')");
        assert_eq!(laravel[0].2, Config);
        let plain = found("src/util.js", "import.meta.env.E");
        assert_eq!(plain[0].2, Client);
    }

    #[test]
    fn finds_sveltekit_imports() {
        let text = "import { SECRET_A, SECRET_B as b } from '$env/static/private';\n\
                    import { PUBLIC_C } from \"$env/static/public\";\n";
        let all = found("src/lib/x.ts", text);
        assert_eq!(all[0], ("SECRET_A".to_owned(), 1, Server));
        assert_eq!(all[1], ("SECRET_B".to_owned(), 1, Server));
        assert_eq!(all[2], ("PUBLIC_C".to_owned(), 2, Client));

        let dynamic = "import { env } from '$env/dynamic/private';\nenv.DYN_VAR\n";
        let expected = [("DYN_VAR", 2, Server)];
        assert_eq!(found("src/lib/y.ts", dynamic), owned(&expected));
    }

    #[test]
    fn finds_t3_env_keys() {
        let text = r#"import { createEnv } from "@t3-oss/env-nextjs";
export const env = createEnv({
  server: {
    DATABASE_URL: z.string().url(),
    // comment, with: punctuation
    "AUTH_SECRET": z.string().min(1, { message: "x" }),
  },
  client: { NEXT_PUBLIC_SITE: z.string() },
  runtimeEnv: {
    DATABASE_URL: process.env.DATABASE_URL,
    NEXT_PUBLIC_SITE: process.env.NEXT_PUBLIC_SITE,
  },
});
const other = process.env.OUTSIDE;
"#;
        let expected = [
            ("DATABASE_URL", 4, Server),
            ("AUTH_SECRET", 6, Server),
            ("NEXT_PUBLIC_SITE", 8, Client),
            ("OUTSIDE", 14, Server),
        ];
        assert_eq!(found("src/env.js", text), owned(&expected));
    }

    #[test]
    fn finds_python_reads() {
        let text = r#"import os
a = os.environ["PY_A"]
b = os.environ.get('PY_B', "x")
c = os.getenv("PY_C")
d = env("DJANGO_D")
e = env.bool("DJANGO_E", default=False)

class Settings(BaseSettings):
    model_config = SettingsConfigDict(env_prefix="APP_")

    database_url: str
    api_key: str = Field(alias="EXTERNAL_KEY")
    _private: int = 1

    def helper(self) -> str:
        local: str = "x"
        return local

class Other:
    not_a_setting: str
"#;
        let expected = [
            "PY_A",
            "PY_B",
            "PY_C",
            "DJANGO_D",
            "DJANGO_E",
            "APP_DATABASE_URL",
            "EXTERNAL_KEY",
        ];
        assert_eq!(names("app/settings.py", text), expected);
    }

    #[test]
    fn finds_reads_in_other_languages() {
        let go = "v := os.Getenv(\"GO_A\")\n_, ok := os.LookupEnv(\"GO_B\")";
        assert_eq!(names("main.go", go), ["GO_A", "GO_B"]);
        let rust = "std::env::var(\"RS_A\"); env!(\"RS_B\"); option_env!(\"RS_C\");";
        let rust_found = found("src/main.rs", rust);
        assert_eq!(rust_found[0], ("RS_A".to_owned(), 1, Server));
        assert_eq!(rust_found[1].2, Build);
        assert_eq!(rust_found.len(), 3);
        let ruby = "ENV['RB_A']\nENV.fetch(\"RB_B\")\nENV.fetch 'RB_C'";
        assert_eq!(names("app/models/x.rb", ruby), ["RB_A", "RB_B", "RB_C"]);
        let php = "env('PHP_A'); getenv(\"PHP_B\"); $_ENV['PHP_C'];";
        assert_eq!(names("app/Http/x.php", php), ["PHP_A", "PHP_B", "PHP_C"]);
        let java = "System.getenv(\"JAVA_A\")";
        assert_eq!(names("src/Main.java", java), ["JAVA_A"]);
        assert_eq!(names("src/Main.kt", java), ["JAVA_A"]);
        let csharp = "Environment.GetEnvironmentVariable(\"CS_A\")";
        assert_eq!(names("Program.cs", csharp), ["CS_A"]);
        let elixir = "System.get_env(\"EX_A\")\nSystem.fetch_env!(\"EX_B\")";
        assert_eq!(names("config/runtime.exs", elixir), ["EX_A", "EX_B"]);
        let prisma = "url = env(\"DATABASE_URL\")";
        let expected = [("DATABASE_URL", 1, Config)];
        assert_eq!(found("schema.prisma", prisma), owned(&expected));
    }

    #[test]
    fn finds_shell_reads() {
        let text = "#!/bin/sh\nLOCAL=1\nexport EXPORTED=2\nfor ITEM in a b; do echo $ITEM; done\n\
                    echo \"$HOME ${DEPLOY_TOKEN:-none} $LOCAL $lower $EXPORTED\"\n";
        let expected = [("DEPLOY_TOKEN", 5, Unknown)];
        assert_eq!(found("deploy.sh", text), owned(&expected));
    }

    #[test]
    fn finds_dockerfile_reads() {
        let text = "FROM node\nARG NODE_VERSION\nENV PORT=3000 HOST=0.0.0.0\nENV LEGACY value\n\
                    RUN echo $NODE_VERSION $API_TOKEN ${PORT}\n";
        let expected = [
            ("NODE_VERSION".to_owned(), 2, Build),
            ("HOST".to_owned(), 3, Config),
            ("PORT".to_owned(), 3, Config),
            ("LEGACY".to_owned(), 4, Config),
            ("API_TOKEN".to_owned(), 5, Build),
        ];
        let mut all = found("Dockerfile", text);
        all.sort_by_key(|(name, line, _)| (*line, name.clone()));
        let mut expected = expected.to_vec();
        expected.sort_by_key(|(name, line, _)| (*line, name.clone()));
        assert_eq!(all, expected);
    }

    #[test]
    fn finds_compose_reads() {
        let text = "services:\n  web:\n    image: \"app:${TAG:-latest}\"\n    command: echo $$NOT\n\
                    \x20   environment:\n      - LIST_VAR=1\n      - BARE_VAR\n\
                    \x20   env_file: .env\n  db:\n    environment:\n      MAP_VAR: x\n      \
                    QUOTED: \"$DB_PASSWORD\"\n";
        let mut all = names("docker-compose.yml", text);
        all.sort();
        let expected = [
            "BARE_VAR",
            "DB_PASSWORD",
            "LIST_VAR",
            "MAP_VAR",
            "QUOTED",
            "TAG",
        ];
        assert_eq!(all, expected);
    }

    #[test]
    fn finds_github_actions_reads() {
        let text = "jobs:\n  test:\n    env:\n      CI_FLAG: 1\n    steps:\n      - run: x\n\
                    \x20       env:\n          TOKEN: ${{ secrets.DEPLOY_TOKEN }}\n          \
                    GH: ${{ secrets.GITHUB_TOKEN }}\n      - if: ${{ vars.FEATURE }}\n";
        let mut all = names(".github/workflows/ci.yml", text);
        all.sort();
        assert_eq!(all, ["CI_FLAG", "DEPLOY_TOKEN", "FEATURE", "GH", "TOKEN"]);
    }

    #[test]
    fn finds_kubernetes_env() {
        let text = "apiVersion: apps/v1\nkind: Deployment\nspec:\n  containers:\n    - name: app\n\
                    \x20     env:\n      - name: K8S_A\n        value: x\n      - name: \"K8S_B\"\n\
                    \x20       valueFrom:\n          secretKeyRef:\n            name: creds\n";
        assert_eq!(names("deploy/app.yaml", text), ["K8S_A", "K8S_B"]);
        let plain = names("config.yml", "env:\n  - name: NOT_K8S\n");
        assert_eq!(plain, Vec::<String>::new());
    }

    #[test]
    fn finds_toml_and_vercel_keys() {
        let wrangler = "name = \"x\"\n[vars]\nAPI_HOST = \"a\"\n[env.production.vars]\n\
                        PROD_ONLY = \"b\"\n[[kv_namespaces]]\nbinding = \"KV\"\n";
        assert_eq!(names("wrangler.toml", wrangler), ["API_HOST", "PROD_ONLY"]);
        let netlify = "[build]\nenvironment = { NODE_VERSION = \"20\", FLAG = \"1\" }\n";
        assert_eq!(names("netlify.toml", netlify), ["NODE_VERSION", "FLAG"]);
        let vercel = r#"{
  "env": { "V_A": "1" },
  "build": { "env": { "V_B": "2" } }
}"#;
        let expected = [("V_A", 2, Config), ("V_B", 3, Config)];
        assert_eq!(found("vercel.json", vercel), owned(&expected));
    }

    #[test]
    fn brackets_skip_strings_and_comments() {
        let text = "f({ a: '}', /* } */ b: [1, 2] // }\n })";
        assert_eq!(matching_close(text, 1), Some(text.len() - 1));
        let open = 2;
        let close = text.len() - 2;
        let keys: Vec<String> = top_level_keys(text, open, close)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(keys, ["a", "b"]);
        assert_eq!(matching_close("(", 0), None);
    }
}
