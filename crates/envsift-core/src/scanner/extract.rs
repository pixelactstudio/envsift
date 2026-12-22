//! Extractors that find env var names in one file, per language.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use super::clues::{Condition, Source};
use super::go::go;
use super::javascript::{javascript, object_names};
use super::python::python;
use super::shell::{dockerfile, shell};
use super::{Usage, UsageContext};
use crate::comments::{Syntax, blank_comments};
use crate::frameworks::frameworks;
use crate::schema::constant_regex;
use crate::text::{LineIndex, indent, is_env_name, lines_with_offsets};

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
    "proxy",
    "route",
    "server",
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
    Spring,
    CSharp,
    Elixir,
    Shell,
    Dockerfile,
    Compose,
    GithubActions,
    Kubernetes,
    Toml,
    Vercel,
    Wrangler,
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
        let is_actions = path.contains(".github/workflows/")
            || path.contains(".github/actions/")
            || name.starts_with("action.");
        if yaml && is_actions {
            return Some(Self::GithubActions);
        }
        // `application.yml`, `application-prod.properties`
        let profile = name.split(['.', '-']).next().unwrap_or_default();
        if (yaml || extension == "properties") && matches!(profile, "application" | "bootstrap") {
            return Some(Self::Spring);
        }
        let language = match name.as_str() {
            "pnpm-lock.yaml" => return None,
            "wrangler.toml" | "fly.toml" | "netlify.toml" => Self::Toml,
            "vercel.json" => Self::Vercel,
            "wrangler.json" | "wrangler.jsonc" => Self::Wrangler,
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
            Self::Spring => "spring",
            Self::CSharp => "csharp",
            Self::Elixir => "elixir",
            Self::Shell => "shell",
            Self::Dockerfile => "dockerfile",
            Self::Compose => "compose",
            Self::GithubActions => "github-actions",
            Self::Kubernetes => "kubernetes",
            Self::Toml => "toml",
            Self::Vercel => "vercel",
            Self::Wrangler => "wrangler",
            Self::Prisma => "prisma",
        }
    }

    fn is_javascript_like(self) -> bool {
        matches!(
            self,
            Self::JavaScript | Self::TypeScript | Self::Vue | Self::Svelte | Self::Astro
        )
    }

    /// Whether files are config, which can hold variables without the word "env".
    fn is_config(self) -> bool {
        matches!(
            self,
            Self::Shell
                | Self::Dockerfile
                | Self::Compose
                | Self::GithubActions
                | Self::Kubernetes
                | Self::Spring
                | Self::Toml
                | Self::Vercel
                | Self::Wrangler
        )
    }

    fn syntax(self) -> Syntax {
        match self {
            Self::Python => Syntax::Hash,
            Self::Ruby
            | Self::Elixir
            | Self::Shell
            | Self::Dockerfile
            | Self::Compose
            | Self::GithubActions
            | Self::Kubernetes
            | Self::Spring
            | Self::Toml => Syntax::Words,
            _ => Syntax::Slashes,
        }
    }
}

/// Which extractor a pattern belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Marker,
    JsObject,
    JsIn,
    JsAlias,
    JsPattern,
    JsCast,
    JsType,
    JsImport,
    JsSchema,
    JsCall,
    JsDynamic,
    JsFunction,
    JsLoadEnv,
    JsImports,
    NestObject,
    NestCall,
    Worker,
    WorkerObject,
    WorkerAlias,
    WorkerBinding,
    SvelteStatic,
    SvelteDynamic,
    CreateEnv,
    Python,
    PythonEnviron,
    PythonAlias,
    PythonRead,
    Decouple,
    PydanticClass,
    PydanticField,
    EnvPrefix,
    Alias,
    Quoted,
    Go,
    GoTag,
    GoPrefix,
    GoNamespace,
    Rust,
    Ruby,
    Php,
    Jvm,
    JvmAnnotation,
    Spring,
    CSharp,
    Elixir,
    Prisma,
    ShellRef,
    ShellAssign,
    ShellNames,
    DockerArg,
    DockerEnv,
    DockerEnvPair,
    YamlScalar,
    ComposeRef,
    ComposeInline,
    ActionsExpression,
    ActionsRef,
    ActionsInline,
    KubernetesName,
    TomlKey,
    TomlInline,
    WranglerVars,
    WranglerBinding,
}

/// `(group, pattern, context)`. `{name}` is replaced by [`NAME_GROUP`]. The first group that
/// matched is the variable name, except for the groups that extractors handle by hand.
const PATTERNS: &[(Group, &str, UsageContext)] = &[
    // What a source file with env reads has somewhere.
    (
        Group::Marker,
        concat!(
            r"env\b|Env\b|ENV|environ\b|GetEnvironmentVariable",
            r"|onfigService|validationSchema|BaseSettings|decouple",
            r#"|envconfig:|mapstructure:|@Value|"\\?\$\{[A-Z]"#
        ),
        Unknown,
    ),
    (Group::JsObject, r"\bprocess\s*(?:\?\s*)?\.\s*env\b", Server),
    (Group::JsObject, r"\bBun\.env\b", Server),
    (Group::JsObject, r"\bimport\.meta\.env\b", Client),
    // `"NAME" in process.env`
    (Group::JsIn, r#"["'`]{name}["'`]\s+in\s+$"#, Unknown),
    // `const env = process.env`, also as a parameter's default and behind `other ??`
    (
        Group::JsAlias,
        concat!(
            r"(?:\b(?:const|let|var)\s+|[({,]\s*){name}\s*(?::[^=;(){}]*)?",
            r"=\s*(?:[\w$.?]+\s*(?:\?\?|\|\|)\s*)?$"
        ),
        Unknown,
    ),
    // `const { NAME }: Env = process.env`
    (Group::JsPattern, r"\}\s*(?::[^=;{}]*)?=\s*$", Unknown),
    (Group::JsCast, r"^\s+as\s+[^()]{1,100}?\)", Unknown),
    (
        Group::JsType,
        concat!(
            r"\b{name}\??\s*:\s*(?:Readonly<\s*)?",
            r"(?:typeof\s+process\.env|(?:NodeJS\.)?ProcessEnv)\b"
        ),
        Unknown,
    ),
    // Vite's `const env = loadEnv(mode, process.cwd(), "")`
    (
        Group::JsLoadEnv,
        r"\b(?:const|let|var)\s+{name}\s*(?::[^=;]*)?=\s*(?:await\s+)?loadEnv\s*\(",
        Unknown,
    ),
    (
        Group::JsImport,
        concat!(
            r#"\{([^{}]*)\}\s*(?:from\s*["'](?:node:)?process["']"#,
            r#"|=\s*(?:globalThis\.)?process\s*(?:;|\n|$))"#
        ),
        Unknown,
    ),
    // Object schemas of zod, valibot, yup, Joi, TypeBox, Effect, envalid and znv.
    (
        Group::JsSchema,
        concat!(
            r"\b(?:object|strictObject|looseObject|Object|Struct|type|shape|extend|safeExtend",
            r"|merge|cleanEnv|parseEnv)\s*\(\s*(?:[\w$.]+\s*,\s*)?\{"
        ),
        Unknown,
    ),
    (
        Group::JsCall,
        r#"\bDeno\.env\.(?:get|has)\(\s*["'`]{name}["'`]"#,
        Server,
    ),
    (
        Group::JsCall,
        concat!(
            r#"\b[cC]onfigService\s*\)?\s*(?:\?\s*)?\.\s*(?:get|getOrThrow)\s*(?:<[^()]*?>)?"#,
            r#"\(\s*["'`]([A-Z][A-Z0-9_]+)["'`]"#
        ),
        Server,
    ),
    // `private readonly config: ConfigService` and `const config = app.get(ConfigService)`
    (
        Group::NestObject,
        r"\b{name}\s*[?!]?\s*:\s*\w*ConfigService\b",
        Server,
    ),
    (
        Group::NestObject,
        r"\b(?:const|let|var)\s+{name}\s*=[^;\n]*\bConfigService\b",
        Server,
    ),
    (
        Group::NestCall,
        concat!(
            r#"\b{name}\s*(?:[?!]\s*)?\.\s*(?:get|getOrThrow)\s*(?:<[^()]*?>)?"#,
            r#"\(\s*["'`]([A-Z][A-Z0-9_]+)["'`]"#
        ),
        Server,
    ),
    // `process.env[name]`
    (
        Group::JsDynamic,
        concat!(
            r"(?:\bprocess\s*(?:\?\s*)?\.\s*env|\bBun\.env|\bimport\.meta\.env)",
            r"(?:\s+as\s+[^()]{1,100}?\))?!?\s*(?:\?\.)?",
            r"\[\s*([\w$]+)(?:\s+as\s[^\]]{1,100})?\s*\]"
        ),
        Server,
    ),
    (
        Group::JsDynamic,
        r"\bDeno\.env\.get\(\s*([\w$]+)\s*\)",
        Server,
    ),
    // `function requireEnv(name` and `const requireEnv = (name`, with the first parameter
    (
        Group::JsFunction,
        r"\bfunction\s+([\w$]+)\s*(?:<[^()]*?>)?\(\s*([\w$]+)",
        Unknown,
    ),
    (
        Group::JsFunction,
        concat!(
            r"\b(?:(?:const|let|var)\s+|exports\.)([\w$]+)\s*(?::[^=;]*)?=\s*(?:async\b\s*)?",
            r"(?:function\b[^(;]*)?(?:<[^()]*?>\s*)?\(?\s*([\w$]+)\s*(?:[?:,)]|=>)"
        ),
        Unknown,
    ),
    (
        Group::JsImports,
        r#"\bimport\s+(?:type\s+)?([^;"'`()]+?)\s+from\b"#,
        Unknown,
    ),
    (
        Group::JsImports,
        concat!(
            r"\b(?:const|let|var)\s+(\{[^{}=]*\}|[\w$]+)\s*=\s*",
            r"(?:await\s+)?(?:import|require)\s*\("
        ),
        Unknown,
    ),
    // Files that run in a Cloudflare Worker. Hono has the same `c.env` everywhere.
    (
        Group::Worker,
        concat!(
            r#"["'](?:hono|@hono/[\w-]+|hono/[\w/-]+|cloudflare:workers"#,
            r#"|@cloudflare/workers-types|@opennextjs/cloudflare)["']"#,
            r"|\b(?:ExportedHandler|ExecutionContext|PagesFunction|EventContext|CloudflareEnv",
            r"|CloudflareBindings)\b"
        ),
        Unknown,
    ),
    (
        Group::WorkerObject,
        r"\b(?:c|ctx|context|this)\.env\b",
        Server,
    ),
    (
        Group::WorkerObject,
        r"\benv\s*(?:<[^()]*?>)?\(\s*(?:c|ctx|context)\s*(?:,[^()]*)?\)",
        Server,
    ),
    (
        Group::WorkerObject,
        r"\bgetCloudflareContext\([^()]*\)\.env\b",
        Server,
    ),
    (
        Group::WorkerAlias,
        concat!(
            r"\b{name}\s*:\s*",
            r"(?:Env|Bindings|CloudflareEnv|CloudflareBindings|Cloudflare\.Env)\s*[,)=]"
        ),
        Unknown,
    ),
    (
        Group::WorkerAlias,
        r#"\bimport\s*\{[^{}]*\b(env)\b[^{}]*\}\s*from\s*["']cloudflare:workers["']"#,
        Unknown,
    ),
    // `DB: D1Database`
    (
        Group::WorkerBinding,
        concat!(
            r"\b{name}\??\s*:\s*(?:Ai|AnalyticsEngineDataset|AutoRAG|BrowserWorker|D1Database",
            r"|DispatchNamespace|DurableObjectNamespace|Fetcher|Hyperdrive|ImagesBinding",
            r"|KVNamespace|Pipeline|Queue|R2Bucket|RateLimit|SecretsStoreSecret|SendEmail",
            r"|Service|Vectorize|VectorizeIndex|WorkerLoader|Workflow)\b"
        ),
        Unknown,
    ),
    (
        Group::SvelteStatic,
        r#"import\s*\{([^}]*)\}\s*from\s*["']\$env/static/(private|public)["']"#,
        Unknown,
    ),
    (Group::SvelteDynamic, r"\benv\.{name}", Unknown),
    (Group::CreateEnv, r"\bcreateEnv\s*\(", Unknown),
    // Not `request.environ`, which has the headers of a request.
    (
        Group::Python,
        r#"os\.environ\[\s*["']{name}["']\s*\]"#,
        Server,
    ),
    (
        Group::Python,
        r#"os\.environ\.(?:get|setdefault|pop)\(\s*["']{name}["']"#,
        Server,
    ),
    (
        Group::Python,
        r#"["']{name}["']\s+(?:not\s+)?in\s+\w*os\.environ\b"#,
        Server,
    ),
    (
        Group::PythonEnviron,
        r#"(?:^|[^.\w])environ\[\s*["']{name}["']\s*\]"#,
        Server,
    ),
    (
        Group::PythonEnviron,
        r#"(?:^|[^.\w])environ\.(?:get|setdefault|pop)\(\s*["']{name}["']"#,
        Server,
    ),
    (
        Group::PythonEnviron,
        r#"["']{name}["']\s+(?:not\s+)?in\s+environ\b"#,
        Server,
    ),
    (
        Group::Python,
        r#"\b(?:os\.)?getenv\(\s*["']{name}["']"#,
        Server,
    ),
    // django-environ and environs. `env.get` is any dictionary.
    (
        Group::Python,
        concat!(
            r#"\benv(?:\.(?:str|bool|int|float|json|list|tuple|dict|url|path|enum|uuid|decimal"#,
            r#"|date|datetime|timedelta|log_level|db|db_url|cache|cache_url|email|email_url"#,
            r#"|search_url|channels|channels_url))?\(\s*["']{name}["']"#
        ),
        Server,
    ),
    (
        Group::PythonAlias,
        concat!(
            r"(?m)^[ \t]*{name}(?:[ \t]*:[^=\n]*)?[ \t]+=[ \t]+",
            r"(?:\w+[ \t]+or[ \t]+)?(?:os\.)?environ[ \t]*$"
        ),
        Unknown,
    ),
    (
        Group::PythonAlias,
        r"\b{name}\s*:\s*[\w.]+(?:\[[^\]\n]*\])?\s*=\s*(?:os\.)?environ\s*[,)]",
        Unknown,
    ),
    (
        Group::PythonRead,
        r#"^(?:\[|\.(?:get|setdefault|pop)\()\s*["']{name}["']"#,
        Unknown,
    ),
    (Group::Decouple, r#"\bconfig\(\s*["']{name}["']"#, Server),
    (
        Group::PydanticClass,
        r"^\s*class\s+{name}\s*\(([^)]*)\)\s*:",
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
        r#"\b(?:validation_)?alias\s*=\s*(AliasChoices\([^)]*\)|["'][^"']*["'])"#,
        Unknown,
    ),
    (Group::Quoted, r#"["']{name}["']"#, Server),
    (
        Group::Go,
        r#"\bos\.(?:Getenv|LookupEnv)\(\s*"{name}""#,
        Server,
    ),
    // `env:"API_KEY,required"` of caarlos0/env, go-envconfig, cleanenv and go-flags,
    // `envconfig:"API_KEY"`, and `mapstructure:"API_KEY"` of viper
    (Group::GoTag, r#"\b(?:env|envconfig):"([^"\n]*)""#, Server),
    (
        Group::GoTag,
        r#"\bmapstructure:"([A-Z][A-Z0-9_]*)[",]"#,
        Server,
    ),
    (
        Group::GoPrefix,
        r#"\b(?:envPrefix|env-prefix):"([^"\n]*)""#,
        Unknown,
    ),
    (
        Group::GoNamespace,
        r#"\benv-namespace:"([^"\n]+)""#,
        Unknown,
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
    // `@Value("${API_KEY}")`
    (
        Group::JvmAnnotation,
        r#"@[A-Za-z][\w.]*\s*\(((?:[^()"]|"(?:[^"\\\n]|\\.)*")*)\)"#,
        Server,
    ),
    // `${API_KEY}` and `${PORT:8080}`. A name in lower case is a property.
    (Group::Spring, r"\$\{([A-Z][A-Z0-9_]*)[:}]", Config),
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
    (Group::ShellRef, r"\$(?:\{[#!]?)?{name}", Unknown),
    (
        Group::ShellAssign,
        r"(?m)(?:^|[\s;&|({]){name}(?:\[[^\]\n]*\])?\+?=",
        Unknown,
    ),
    (Group::ShellAssign, r"\b(?:for|select)\s+{name}", Unknown),
    (Group::ShellAssign, r"\bprintf\s+-v\s+{name}", Unknown),
    (Group::ShellAssign, r"\bgetopts\s+\S+\s+{name}", Unknown),
    (
        Group::ShellAssign,
        r"\b(?:mapfile|readarray)(?:\s+-d\s+\S+|\s+-\w+)*\s+{name}",
        Unknown,
    ),
    // Commands that take the names of the variables they set.
    (Group::ShellNames, r"\bread\b([^\n;|&<]*)", Unknown),
    (
        Group::ShellNames,
        r"\b(?:local|declare|typeset)\b([^\n;|&<]*)",
        Unknown,
    ),
    (Group::DockerArg, r"(?im)^\s*ARG\s+{name}", Build),
    (
        Group::DockerEnv,
        r"(?im)^[ \t]*ENV[ \t]+((?:[^\\\n]|\\[ \t]*\r?\n(?:[ \t]*\n)*|\\)*)",
        Config,
    ),
    (Group::DockerEnvPair, r"(?:^|\s){name}=", Config),
    // `key: |` and `- >-`
    (
        Group::YamlScalar,
        r"^(\s*(?:-\s+)*)([^\s|>].*:\s+)?[|>][-+0-9]{0,2}\s*$",
        Unknown,
    ),
    (Group::ComposeRef, r"\$\$|\$\{{name}|\${name}", Config),
    (
        Group::ComposeInline,
        r"(?m)^[ \t]*environment:[ \t]*\{",
        Config,
    ),
    (Group::ActionsExpression, r"\$\{\{(.*?)\}\}", Unknown),
    (
        Group::ActionsExpression,
        r"(?m)^[ \t]*(?:-[ \t]+)?if:(.*)$",
        Unknown,
    ),
    (
        Group::ActionsRef,
        r"(?:^|[^\w.-])(?:secrets|vars|env)(?:\.|\[\s*'){name}",
        Build,
    ),
    (
        Group::ActionsInline,
        r"(?m)^[ \t]*(?:-[ \t]+)?env:[ \t]*\{",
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
    (Group::WranglerVars, r#""vars"\s*:\s*\{"#, Config),
    // `binding = "DB"` and `{ "name": "COUNTER", "class_name": "Counter" }`
    (
        Group::WranglerBinding,
        r#"\bbinding"?\s*[=:]\s*"{name}""#,
        Unknown,
    ),
    (
        Group::WranglerBinding,
        r#"\bname"?\s*[=:]\s*"{name}"\s*,?\s*"?class_name\b"#,
        Unknown,
    ),
];

pub(super) struct Compiled {
    group: Group,
    pub(super) regex: Regex,
    pub(super) context: UsageContext,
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
    // Unicode word boundaries are slow in text that is not plain ASCII, and no name needs them.
    let pattern = pattern.replace(r"\b", r"(?-u:\b)");
    Regex::new(&pattern).expect("scanner patterns are valid")
}

pub(super) fn patterns(group: Group) -> impl Iterator<Item = &'static Compiled> {
    COMPILED
        .iter()
        .filter(move |compiled| compiled.group == group)
}

/// A mention before it gets a line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hit {
    pub(super) name: String,
    pub(super) offset: usize,
    pub(super) context: UsageContext,
    /// What has to be true so that it counts.
    pub(super) condition: Option<Condition>,
}

impl Hit {
    pub(super) fn new(name: &str, offset: usize, context: UsageContext) -> Self {
        Self {
            name: name.to_owned(),
            offset,
            context,
            condition: None,
        }
    }
}

/// Every variable mentioned in `text`, and what the file says about others.
pub(super) fn extract(language: Language, path: &str, text: &str) -> Source {
    let mut source = Source::default();
    // Most files do not mention the env at all.
    if !language.is_config() && !group_matches(Group::Marker, text) {
        return source;
    }
    let clean = blank_comments(text, language.syntax());
    let text: &str = &clean;
    let mut hits = Vec::new();
    match language {
        Language::JavaScript
        | Language::TypeScript
        | Language::Vue
        | Language::Svelte
        | Language::Astro => javascript(text, &mut hits, &mut source),
        Language::Python => python(text, &mut hits),
        Language::Go => go(text, &mut hits),
        Language::Rust => apply(Group::Rust, text, &mut hits),
        Language::Ruby => apply(Group::Ruby, text, &mut hits),
        Language::Php => apply(Group::Php, text, &mut hits),
        Language::Java | Language::Kotlin => jvm(language, text, &mut hits),
        Language::Spring => spring(text, &mut hits),
        Language::CSharp => apply(Group::CSharp, text, &mut hits),
        Language::Elixir => apply(Group::Elixir, text, &mut hits),
        Language::Prisma => apply(Group::Prisma, text, &mut hits),
        Language::Shell => shell(text, &mut hits),
        Language::Dockerfile => dockerfile(text, &mut hits),
        Language::Compose => compose(text, &mut hits),
        Language::GithubActions => github_actions(text, &mut hits),
        Language::Kubernetes => kubernetes(text, &mut hits),
        Language::Toml => {
            toml(text, &mut hits);
            source.bindings = names(Group::WranglerBinding, text);
        }
        Language::Vercel => vercel(text, &mut hits),
        Language::Wrangler => {
            objects(Group::WranglerVars, language, text, &mut hits);
            source.bindings = names(Group::WranglerBinding, text);
        }
    }
    if hits.is_empty() {
        return source;
    }
    let context = file_context(language, path, text);
    for hit in &mut hits {
        hit.context = context.unwrap_or(hit.context);
        // Bundlers copy these into the code of the browser, whatever file reads them.
        if language.is_javascript_like() && has_public_prefix(&hit.name) {
            hit.context = Client;
        }
    }
    finish(language, path, text, hits, &mut source);
    source
}

fn finish(language: Language, path: &str, text: &str, mut hits: Vec<Hit>, source: &mut Source) {
    // Without a condition first, so that such a mention is the one that stays.
    hits.sort_by_key(|hit| (hit.offset, hit.condition.is_some()));
    let lines = LineIndex::new(text);
    let mut seen = HashSet::new();
    for hit in hits {
        let line = lines.line(hit.offset);
        let place = (hit.name.clone(), line);
        if !is_env_name(&hit.name) || seen.contains(&(None, place.clone())) {
            continue;
        }
        if !seen.insert((hit.condition.clone(), place)) {
            continue;
        }
        let usage = Usage {
            variable: hit.name,
            file: path.to_owned(),
            line,
            language: language.as_str().to_owned(),
            context: hit.context,
        };
        match hit.condition {
            None => source.usages.push(usage),
            Some(condition) => source.open.push((condition, usage)),
        }
    }
}

/// Runs every pattern of a group; the first group that matched is the name.
pub(super) fn apply(group: Group, text: &str, hits: &mut Vec<Hit>) {
    for compiled in patterns(group) {
        for captures in compiled.regex.captures_iter(text) {
            if let Some(name) = captures.iter().skip(1).flatten().next() {
                hits.push(Hit::new(name.as_str(), name.start(), compiled.context));
            }
        }
    }
}

/// What the patterns of a group find, without a place.
pub(super) fn names(group: Group, text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    apply(group, text, &mut hits);
    hits.into_iter().map(|hit| hit.name).collect()
}

/// `from "name"`, `import "name"`, `import("name")` and `require("name")`. The words come first,
/// so the search is fast: it runs over every file.
static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"\b(?:(?P<from>from)\s*|import\s*(?:\(\s*)?|require\s*\(\s*)"#,
        r#"["'](?P<name>[^"'\s]+)["']"#,
    ))
});

/// What a file imports: names of packages, and paths that start with a dot. Not the imports of
/// types, which are gone when the code runs.
pub(super) fn imports(language: Language, text: &str) -> Vec<String> {
    if !language.is_javascript_like() {
        return Vec::new();
    }
    let found = IMPORT.captures_iter(text).filter_map(|found| {
        let before = &text[..found.get(0)?.start()];
        let line = before.rsplit('\n').next().unwrap_or(before);
        let is_import = found.name("from").is_none() || imports_code(before);
        let name = found.name("name")?.as_str();
        (is_import && !line.contains("//")).then(|| name.to_owned())
    });
    found.collect()
}

/// Whether the text before `from` starts an import or export of more than types: `import { a }`.
fn imports_code(before: &str) -> bool {
    let is_in_clause = |c: char| c.is_alphanumeric() || "_$*{}, \t\r\n".contains(c);
    let start = before.trim_end_matches(is_in_clause).len();
    let mut lines = before[start..].lines().rev().map(str::trim_start);
    let what = lines.find_map(|line| {
        let what = line.strip_prefix("import");
        let what = what.or_else(|| line.strip_prefix("export"))?;
        what.starts_with([' ', '{', '*']).then_some(what)
    });
    // `import type from "a"` has a default import with this name.
    what.is_some_and(|what| {
        let types = what.trim_start().strip_prefix("type ");
        types.is_none_or(|types| types.trim().is_empty())
    })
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
    // `sentry.server.config.ts` runs with the app.
    if file_name.contains(".config.") && stem != "sentry" {
        return Some(Build);
    }
    if has_directive(text, "use client") {
        return Some(Client);
    }
    let server_directory = directories
        .split('/')
        .any(|directory| SERVER_DIRECTORIES.contains(&directory));
    let server_file = file_name.contains(".server.")
        || file_name.starts_with("sentry.edge.")
        || SERVER_STEMS.contains(&stem);
    if server_directory || server_file || has_directive(text, "use server") {
        return Some(Server);
    }
    if file_name.contains(".client.") || stem == "instrumentation-client" {
        return Some(Client);
    }
    match language {
        Language::Vue | Language::Svelte => Some(Client),
        Language::Astro => Some(Server),
        _ => None,
    }
}

/// Whether a file starts with a directive such as `"use client"`.
fn has_directive(text: &str, directive: &str) -> bool {
    let text = text.trim_start().strip_prefix(['"', '\'']);
    let rest = text.and_then(|text| text.strip_prefix(directive));
    rest.is_some_and(|rest| rest.starts_with(['"', '\'']))
}

/// Whether a framework gives variables with this name to the browser.
fn has_public_prefix(name: &str) -> bool {
    let mut prefixes = frameworks().iter().flat_map(|each| &each.public_prefixes);
    prefixes.any(|prefix| !prefix.is_empty() && name.starts_with(prefix.as_str()))
}

/// Whether any pattern of a group matches.
pub(super) fn group_matches(group: Group, text: &str) -> bool {
    patterns(group).any(|compiled| compiled.regex.is_match(text))
}

/// The first capture of the first pattern in a group that matches: `(text, offset)`.
pub(super) fn first_capture(group: Group, text: &str) -> Option<(&str, usize)> {
    patterns(group).find_map(|compiled| {
        let found = compiled.regex.captures(text)?.get(1)?;
        Some((found.as_str(), found.start()))
    })
}

pub(super) fn is_upper_name(name: &str) -> bool {
    name.bytes()
        .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
}

/// Lines of a YAML file without empty ones and without the text of block scalars (`run: |`),
/// which is another language.
fn yaml_lines(text: &str) -> Vec<(usize, &str)> {
    let mut scalar: Option<usize> = None;
    let mut lines = lines_with_offsets(text);
    lines.retain(|(_, line)| {
        if line.trim().is_empty() || scalar.is_some_and(|level| indent(line) > level) {
            return false;
        }
        let mut found = patterns(Group::YamlScalar);
        let found = found.find_map(|compiled| compiled.regex.captures(line));
        scalar = found.map(|found| {
            let start = found.get(1).map_or("", |start| start.as_str());
            // The text is indented more than the key, or than the `-` without one.
            let has_key = found.get(2).is_some();
            let dash = start.rfind('-').filter(|_| !has_key);
            dash.unwrap_or(start.len())
        });
        true
    });
    lines
}

/// Top-level lines of every YAML block opened by `key:`, including list items written at
/// the key's indent.
fn yaml_block_lines<'a>(lines: &[(usize, &'a str)], key: &str) -> Vec<(usize, &'a str)> {
    let header = format!("{key}:");
    let mut found = Vec::new();
    for (index, (_, line)) in lines.iter().enumerate() {
        let content = line.trim_start();
        let content = content.strip_prefix("- ").map_or(content, str::trim_start);
        let rest = content.strip_prefix(&header).map(str::trim);
        // `env: &shared` opens a block too.
        if !rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('&')) {
            continue;
        }
        // In `- env:` the block belongs to the key, not to the dash.
        let base = line.len() - content.len();
        let mut item_indent = None;
        for &(offset, body_line) in &lines[index + 1..] {
            let body_indent = indent(body_line);
            let list_item = body_indent == base && body_line.trim_start().starts_with("- ");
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
    let list_item = trimmed.strip_prefix("- ").map(str::trim_start);
    let item = list_item.unwrap_or(trimmed);
    let unquoted = item.trim_start_matches(['"', '\'']);
    let length = unquoted
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    let name = &unquoted[..length];
    let rest = unquoted[length..].trim_start_matches(['"', '\'']);
    // A name without a value is only possible in a list.
    let is_bare = rest.trim().is_empty() && list_item.is_some();
    let follows = is_bare || rest.starts_with(['=', ':']);
    let offset = line.len() - unquoted.len();
    (is_env_name(name) && follows).then_some((name, offset))
}

fn yaml_block_names(text: &str, key: &str, context: UsageContext, hits: &mut Vec<Hit>) {
    let lines = yaml_lines(text);
    for (offset, line) in yaml_block_lines(&lines, key) {
        if let Some((name, at)) = yaml_item_name(line) {
            hits.push(Hit::new(name, offset + at, context));
        }
    }
}

/// Keys of the objects that the patterns of a group open.
fn objects(group: Group, language: Language, text: &str, hits: &mut Vec<Hit>) {
    let names = object_names(text, language.syntax(), group).into_iter();
    hits.extend(names.map(|(name, offset, context)| Hit::new(name, offset, context)));
}

/// Docker Compose `${VAR}` interpolation and `environment:` keys.
fn compose(text: &str, hits: &mut Vec<Hit>) {
    apply(Group::ComposeRef, text, hits);
    yaml_block_names(text, "environment", Config, hits);
    objects(Group::ComposeInline, Language::Compose, text, hits);
}

/// GitHub Actions `secrets.X`, `vars.X`, `env.X` in expressions and `env:` keys.
fn github_actions(text: &str, hits: &mut Vec<Hit>) {
    let mut found = Vec::new();
    for compiled in patterns(Group::ActionsExpression) {
        for captures in compiled.regex.captures_iter(text) {
            let Some(expression) = captures.get(1) else {
                continue;
            };
            let mut names = Vec::new();
            apply(Group::ActionsRef, expression.as_str(), &mut names);
            for hit in names {
                let end = hit.offset + hit.name.len();
                // `env.some-key`
                if !expression.as_str()[end..].starts_with('-') {
                    let offset = expression.start() + hit.offset;
                    found.push(Hit { offset, ..hit });
                }
            }
        }
    }
    yaml_block_names(text, "env", Build, &mut found);
    let language = Language::GithubActions;
    objects(Group::ActionsInline, language, text, &mut found);
    hits.extend(found.into_iter().filter(|hit| hit.name != "GITHUB_TOKEN"));
}

/// `System.getenv`, and `${NAME}` in annotations such as `@Value`.
fn jvm(language: Language, text: &str, hits: &mut Vec<Hit>) {
    apply(Group::Jvm, text, hits);
    for compiled in patterns(Group::JvmAnnotation) {
        for arguments in compiled.regex.captures_iter(text) {
            let Some(arguments) = arguments.get(1) else {
                continue;
            };
            let mut found = Vec::new();
            apply(Group::Spring, arguments.as_str(), &mut found);
            // In Kotlin `${NAME}` is a constant and `\${NAME}` is for Spring.
            found.retain(|hit| {
                let before = &arguments.as_str()[..hit.offset - "${".len()];
                language != Language::Kotlin || before.ends_with('\\')
            });
            hits.extend(found.into_iter().map(|hit| Hit {
                offset: arguments.start() + hit.offset,
                context: compiled.context,
                ..hit
            }));
        }
    }
}

/// `application.yml` and `application.properties` of Spring, Quarkus and Micronaut.
fn spring(text: &str, hits: &mut Vec<Hit>) {
    // Argo CD calls a manifest `application.yaml`.
    if text.contains("apiVersion:") {
        kubernetes(text, hits);
    } else {
        apply(Group::Spring, text, hits);
    }
}

/// Kubernetes `env: - name: X`.
fn kubernetes(text: &str, hits: &mut Vec<Hit>) {
    if !(text.contains("apiVersion:") && text.contains("kind:")) {
        return;
    }
    let lines = yaml_lines(text);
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
    use super::super::clues::Clues;
    use super::*;

    fn found(path: &str, text: &str) -> Vec<(String, usize, UsageContext)> {
        let language = Language::detect(path).unwrap();
        let mut clues = Clues::default();
        clues.add(extract(language, path, text));
        let (usages, _) = clues.finish();
        usages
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
    fn finds_what_a_file_imports() {
        let text = "\
import a, { b } from \"@acme/a\";
import {
  c,
} from './c'
import type { T } from \"@acme/types\";
export type Foo = { a: string }
export * from \"../d\";
import \"@acme/e/setup\"
// import f from \"@acme/f\";
const g = require('@acme/g'); // require('@acme/h')
const i = lazy(() => import(\"./i\"));
const text = \"from 'nowhere'\";
";
        let expected = ["@acme/a", "./c", "../d", "@acme/e/setup", "@acme/g", "./i"];
        assert_eq!(imports(Language::TypeScript, text), expected);
        assert_eq!(imports(Language::Python, "import a\n"), [""; 0]);
    }

    #[test]
    fn every_pattern_compiles() {
        assert_eq!(COMPILED.len(), PATTERNS.len());
    }

    #[test]
    fn only_reads_files_with_a_marker() {
        let marked = [
            "process.env",
            "option_env!",
            "NodeJS.ProcessEnv",
            "createEnv(",
            "os.LookupEnv(",
            "os.Getenv(",
            "os.environ[",
            "$_ENV[",
            "Environment.GetEnvironmentVariable(",
            "System.fetch_env!(",
            "`envconfig:\"A\"`",
            "@Value(\"${a}\")",
            "url = \"${A}\"",
        ];
        for text in marked {
            assert!(group_matches(Group::Marker, text), "{text}");
        }
        assert!(!group_matches(
            Group::Marker,
            "the environment of an envelope"
        ));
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
            ("actions/setup/action.yml", Some(Language::GithubActions)),
            ("wrangler.toml", Some(Language::Toml)),
            ("wrangler.jsonc", Some(Language::Wrangler)),
            ("Cargo.toml", None),
            ("pnpm-lock.yaml", None),
            ("vercel.json", Some(Language::Vercel)),
            ("package.json", None),
            (".env", None),
            ("README.md", None),
            ("prisma/schema.prisma", Some(Language::Prisma)),
            ("resources/application.yml", Some(Language::Spring)),
            ("application-prod.properties", Some(Language::Spring)),
            ("messages.properties", None),
            ("applications.yaml", Some(Language::Kubernetes)),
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
        let next = found("src/instrumentation-client.ts", "process.env.F");
        assert_eq!(next[0].2, Client);
        let sentry = found("sentry.edge.config.ts", "process.env.G");
        assert_eq!(sentry[0].2, Server);
    }

    #[test]
    fn public_names_run_on_the_client() {
        let text = "process.env.NEXT_PUBLIC_URL; process.env.KEY";
        let expected = [("NEXT_PUBLIC_URL", 1, Client), ("KEY", 1, Server)];
        assert_eq!(found("app/api/route.ts", text), owned(&expected));
        assert_eq!(found("deploy.sh", "echo $VITE_A")[0].2, Unknown);
    }

    #[test]
    fn comments_do_not_count() {
        let cases = [
            (
                "a.ts",
                "// process.env.A\n/* process.env.B */ process.env.C // 'D' in process.env",
            ),
            (
                "a.py",
                "# os.environ['A']\nos.environ['C']  # os.getenv('B')",
            ),
            ("a.go", "// os.Getenv(\"A\")\nos.Getenv(\"C\")"),
            ("a.sh", "# $A\necho $C # ${B}"),
            ("Dockerfile", "# ENV A=1\nENV C=1"),
            ("compose.yml", "# ${A}\nimage: ${C} # $B"),
            ("schema.prisma", "// env(\"A\")\nurl = env(\"C\")"),
        ];
        for (path, text) in cases {
            assert_eq!(names(path, text), ["C"], "{path}");
        }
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
        // `$_SERVER` has the headers of a request.
        let php = "env('PHP_A'); getenv(\"PHP_B\"); $_ENV['PHP_C']; $_SERVER['REMOTE_ADDR'];";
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
    fn github_actions_scripts_are_not_yaml() {
        let text = r#"env: &shared
  A: 1
jobs:
  x:
    environment: { name: production }
    env: { B: "1, 2", C: x }
    if: env.D == 'x' && vars['E'] != steps.env.outputs
    steps:
      - run: |
          if x; then
            env:
              path: 1
          fi
        env:
          F: ${{ env.key-1 }}${{ secrets.G || secrets.H }}
          I: |
            else: 1
      - env:
          J: 1
        with:
          other: 1
      - with:
          script: 1
"#;
        let mut all = names(".github/workflows/ci.yml", text);
        all.sort();
        assert_eq!(all, ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"]);
    }

    #[test]
    fn finds_kubernetes_env() {
        let text = "apiVersion: apps/v1\nkind: Deployment\nspec:\n  containers:\n    - name: app\n\
                    \x20     env:\n      - name: K8S_A\n        value: x\n      - name: \"K8S_B\"\n\
                    \x20       valueFrom:\n          secretKeyRef:\n            name: creds\n";
        assert_eq!(names("deploy/app.yaml", text), ["K8S_A", "K8S_B"]);
        // Argo CD
        assert_eq!(names("application.yaml", text), ["K8S_A", "K8S_B"]);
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
        let json = "{ // }\n \"vars\": { \"A\": \"}\", \"B\": { \"x\": 1 }, },\n\
                    \"env\": { \"dev\": { \"vars\": { \"C\": 1 } } } }";
        assert_eq!(names("wrangler.jsonc", json), ["A", "B", "C"]);
        let vercel = r#"{
  "env": { "V_A": "1" },
  "build": { "env": { "V_B": "2" } }
}"#;
        let expected = [("V_A", 2, Config), ("V_B", 3, Config)];
        assert_eq!(found("vercel.json", vercel), owned(&expected));
    }
}
