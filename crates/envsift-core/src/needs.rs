//! Which variables an app needs to start, read from its code.
//!
//! An example file with 150 blank variables rarely says which ones matter, but the code does:
//! a check at the top of a config file that throws, a zod or pydantic schema, `ENV.fetch`,
//! `${DB_PASSWORD:?}` in a Compose file. [`find`] collects that evidence. Checks inside
//! functions do not count, because they only run when a feature is used.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use ignore::WalkBuilder;
use regex::{Match, Regex};
use serde::Serialize;

use crate::scanner::{
    Language, MAX_FILE_BYTES, SKIP_DIRS, ScanError, ScanOptions, relative_path, scan,
};
use crate::schema::constant_regex;

/// Folders with code that does not run when the app starts.
const SKIPPED_FOLDERS: &[&str] = &[
    "__mocks__",
    "__tests__",
    "docs",
    "e2e",
    "example",
    "example-apps",
    "examples",
    "fixtures",
    "playwright",
    "scripts",
    "spec",
    "test",
    "tests",
];

/// Parts of file names that mark tests, tools and seeds.
const SKIPPED_NAMES: &[&str] = &[".spec.", ".test.", "playwright", "seed", "vitest", "jest"];

/// Parts of file names that usually hold the env schema of an app.
const SETTINGS_NAMES: &[&str] = &["config", "env", "settings"];

/// Lines after a check in which its `throw` has to appear.
const CHECK_LINES: usize = 5;

/// Longest schema entry that is read, in bytes.
const MAX_ENTRY_LEN: usize = 4000;

/// What the code says about one variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Need {
    /// Variable name.
    pub variable: String,
    /// Whether the app stops without it. False when a schema calls it optional or has a default.
    pub required: bool,
    /// File relative to the project root, with `/` separators.
    pub file: String,
    /// 1-based line.
    pub line: usize,
}

/// Evidence for `names` in the code under `root`. A variable that one file requires and another
/// calls optional is required.
pub fn find(root: &Path, names: &BTreeSet<String>) -> Result<BTreeMap<String, Need>, ScanError> {
    let mut files: BTreeSet<String> = scan(root, &ScanOptions::default())?
        .usages
        .into_iter()
        .filter(|usage| names.contains(&usage.variable))
        .map(|usage| usage.file)
        .collect();
    files.extend(settings_files(root));

    let mut needs: BTreeMap<String, Need> = BTreeMap::new();
    for file in files.iter().filter(|file| runs_at_start(file)) {
        let Ok(bytes) = fs::read(root.join(file)) else {
            continue;
        };
        for need in find_in_source(file, &String::from_utf8_lossy(&bytes), names) {
            let known = needs.get(&need.variable);
            if known.is_none_or(|known| need.required && !known.required) {
                needs.insert(need.variable.clone(), need);
            }
        }
    }
    Ok(needs)
}

/// Evidence for `names` in one file. `path` decides the language.
pub fn find_in_source(path: &str, text: &str, names: &BTreeSet<String>) -> Vec<Need> {
    let mut found: Vec<(String, bool, usize)> = Vec::new();
    match Language::detect(path) {
        Some(Language::JavaScript | Language::TypeScript) => {
            top_level_checks(text, names, &mut found);
            schema_entries(text, &mut found);
            matches(&JS_HELPER, text, &mut found);
        }
        Some(Language::Python) => {
            matches(&PYTHON_SUBSCRIPT, text, &mut found);
            matches(&PYTHON_HELPER, text, &mut found);
            pydantic_fields(text, &mut found);
        }
        Some(Language::Ruby) => matches(&RUBY_FETCH, text, &mut found),
        Some(Language::Rust) => matches(&RUST_EXPECT, text, &mut found),
        Some(Language::Compose) => matches(&COMPOSE_REQUIRED, text, &mut found),
        _ => {}
    }
    found
        .into_iter()
        .filter(|(name, ..)| names.contains(name))
        .map(|(variable, required, offset)| Need {
            variable,
            required,
            file: path.to_owned(),
            line: text[..offset].matches('\n').count() + 1,
        })
        .collect()
}

/// Files that may hold a schema without a direct mention of a variable, such as
/// `z.object({...}).parse(process.env)`.
fn settings_files(root: &Path) -> Vec<String> {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .require_git(false)
        .git_global(false)
        .max_filesize(Some(MAX_FILE_BYTES))
        .filter_entry(|entry| {
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || !is_dir || !SKIP_DIRS.contains(&name.as_ref())
        });
    builder
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            SETTINGS_NAMES.iter().any(|part| name.contains(part))
        })
        .filter_map(|entry| relative_path(root, entry.path()))
        .filter(|path| {
            matches!(
                Language::detect(path),
                Some(Language::JavaScript | Language::TypeScript | Language::Python)
            )
        })
        .collect()
}

fn runs_at_start(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    !folders
        .split('/')
        .any(|folder| SKIPPED_FOLDERS.contains(&folder))
        && !SKIPPED_NAMES.iter().any(|part| name.contains(part))
}

/// `requireEnv("NAME")`, `mustGetEnv("NAME")`, `getEnvOrThrow("NAME")` at the top level.
static JS_HELPER: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r#"(?m)^\S.*?\b(?:(?:require|must|assert|ensure)\w*(?:Env|Var)\w*|\w+OrThrow)\(\s*["'`]([A-Z][A-Z0-9_]*)["'`]\s*\)"#,
    )
});

/// `NAME = os.environ["NAME"]` at the top level.
static PYTHON_SUBSCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"(?m)^\w[^#\n]*=\s*[^#\n]*\benviron\[\s*["']([A-Za-z_]\w*)["']\s*\]"#)
});

/// django-environ `env("NAME")` and decouple `config("NAME")` without a default.
static PYTHON_HELPER: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"(?m)^\w[^#\n]*=\s*(?:env|config)(?:\.\w+)?\(\s*["']([A-Za-z_]\w*)["']\s*\)"#)
});

/// `ENV.fetch("NAME")` without a default. A block after it is a default too.
static RUBY_FETCH: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"(?m)\bENV\.fetch\(\s*["']([A-Z][A-Z0-9_]*)["']\s*\)\s*(?:$|[^{\s])"#)
});

/// `env::var("NAME").expect(...)`, `.unwrap()` and `env!("NAME")`.
static RUST_EXPECT: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r#"\benv::var\(\s*"([A-Z][A-Z0-9_]*)"\s*\)\s*\.(?:expect|unwrap)\(|\benv!\(\s*"([A-Z][A-Z0-9_]*)""#,
    )
});

/// `${NAME:?message}` and `${NAME?message}`.
static COMPOSE_REQUIRED: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\$\{([A-Za-z_]\w*):?\?"));

/// Every match of a pattern whose first group is a required variable.
fn matches(pattern: &Regex, text: &str, found: &mut Vec<(String, bool, usize)>) {
    for captures in pattern.captures_iter(text) {
        if let Some(name) = captures.iter().skip(1).flatten().next() {
            found.push((name.as_str().to_owned(), true, name.start()));
        }
    }
}

/// `!process.env.NAME` and `process.env.NAME === undefined`.
static JS_MISSING: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r#"!\s*(?:process|Bun)\.env(?:\.([A-Z][A-Z0-9_]*)|\[\s*["']([A-Z][A-Z0-9_]*)["']\s*\])|\bprocess\.env\.([A-Z][A-Z0-9_]*)\s*={2,3}\s*(?:undefined|null|""|'')"#,
    )
});

static JS_WORD: LazyLock<Regex> = LazyLock::new(|| constant_regex(r"\b[A-Z][A-Z0-9_]+\b"));

/// `if (!process.env.NAME) throw ...` at the top level of a file. A check with `&&` depends on
/// something else. With `if (!uri) throw new Error("Set MONGODB_URI")` the message has the name.
fn top_level_checks(text: &str, names: &BTreeSet<String>, found: &mut Vec<(String, bool, usize)>) {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if !line.starts_with("if (") && !line.starts_with("if(") {
            continue;
        }
        let statement = top_level_statement(&text[start..]);
        let Some(stop) = ["throw ", "process.exit("]
            .iter()
            .filter_map(|stop| statement.find(stop))
            .min()
        else {
            continue;
        };
        let (condition, consequence) = statement.split_at(stop);
        if condition.contains("&&") {
            continue;
        }
        let before = found.len();
        matches(&JS_MISSING, condition, found);
        // `a !== b` compares; only `!a` says that something is missing.
        if found.len() == before && condition.replace("!=", "").contains('!') {
            let message = JS_WORD.find_iter(consequence);
            let wanted = message.filter(|word| names.contains(word.as_str()));
            found.extend(wanted.map(|word| (word.as_str().to_owned(), true, 0)));
        }
        for (.., at) in &mut found[before..] {
            // The line of the `if`, which is where a reader looks first.
            *at = start;
        }
    }
}

/// The first lines of a statement, up to the bracket that closes it.
fn top_level_statement(text: &str) -> &str {
    let mut end = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index == CHECK_LINES || (index > 0 && !line.starts_with([' ', '\t'])) {
            break;
        }
        end += line.len();
    }
    &text[..end]
}

/// Files where object keys can be variables of an env schema.
static JS_SCHEMA_FILE: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r"\b(?:createEnv|cleanEnv|defineEnv)\(|(?:process|import\.meta)\.env\b")
});

static JS_ENTRY: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r#"(?m)^[ \t]*["']?([A-Z][A-Z0-9_]*)["']?\s*:\s*"#));

/// A zod, valibot, yup or Joi validator, or one of envalid's.
static JS_VALIDATOR: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r"(?:^|[\s?:(])(?:z|zod|v|yup|Yup|joi|Joi)\s*\.\s*(\w+)|^(?:str|bool|num|email|host|port|url|json)\(",
    )
});

/// Ways to say that a value may be missing.
static JS_OPTIONAL: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r"\b(?:optional|nullish|nullable|default|catch|prefault|exactOptional)\s*\(|\b(?:default|devDefault)\s*:",
    )
});

/// `const projectIds = z.string()`, a validator with a name of its own.
static JS_NAMED: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r"(?m)^(?:export )?(?:const|let|var) (\w+)(?:\s*:[^=\n]+)?\s*=\s*")
});

/// The use of one: `projectIds` or `projectIds.default("")`, but not `env.PORT`.
static JS_NAME: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"^([A-Za-z_$]\w*)\s*(?:\.\s*[a-z]\w*\(|//|$)"));

/// How many named validators are followed to the one that decides.
const MAX_NAMED: usize = 3;

/// `NAME: z.string().min(1)` in t3-env, zod, valibot and envalid schemas.
fn schema_entries(text: &str, found: &mut Vec<(String, bool, usize)>) {
    if !JS_SCHEMA_FILE.is_match(text) {
        return;
    }
    for captures in JS_ENTRY.captures_iter(text) {
        let (Some(all), Some(name)) = (captures.get(0), captures.get(1)) else {
            continue;
        };
        let entry = entry_text(&text[all.end()..]);
        if let Some(required) = is_required(text, entry, MAX_NAMED) {
            found.push((name.as_str().to_owned(), required, name.start()));
        }
    }
}

/// Whether a validator refuses a missing value. `None` when `entry` is no validator. One that is
/// defined elsewhere in the file counts too. yup and Joi values are optional until `.required()`.
fn is_required(text: &str, entry: &str, follow: usize) -> Option<bool> {
    // A definition with a validator somewhere inside, such as `createEnv({...})`, is none itself.
    let is_validator = |found: &Match<'_>| found.start() == 0 || follow == MAX_NAMED;
    if let Some(validator) = JS_VALIDATOR.find(entry).filter(is_validator) {
        let library = validator
            .as_str()
            .trim_start_matches([' ', '\n', '?', ':', '('])
            .to_ascii_lowercase();
        return Some(if library.starts_with("yup") || library.starts_with("joi") {
            entry.contains(".required(")
        } else {
            !JS_OPTIONAL.is_match(entry)
        });
    }
    let name = JS_NAME.captures(entry)?.get(1)?.as_str();
    if JS_OPTIONAL.is_match(entry) {
        return Some(false);
    }
    let follow = follow.checked_sub(1)?;
    let definition = JS_NAMED
        .captures_iter(text)
        .find(|named| named.get(1).is_some_and(|known| known.as_str() == name))?
        .get(0)?;
    is_required(text, definition_text(&text[definition.end()..]), follow)
}

/// The rest of a top-level definition: up to the next line that starts a new statement.
fn definition_text(text: &str) -> &str {
    let goes_on = |c: char| c.is_whitespace() || ".)]}?:".contains(c);
    let end = text
        .match_indices('\n')
        .map(|(at, _)| at)
        .find(|at| !text[at + 1..].starts_with(goes_on));
    &text[..end.unwrap_or(text.len())]
}

/// An object entry: up to the comma or bracket that ends it, outside strings and comments.
fn entry_text(text: &str) -> &str {
    let mut depth = 0_usize;
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if at > MAX_ENTRY_LEN {
            return &text[..at];
        }
        if let Some(open) = quote {
            match c {
                '\\' => {
                    chars.next();
                }
                _ if c == open => quote = None,
                _ => {}
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' => quote = Some(c),
            '/' if chars.peek().is_some_and(|(_, next)| *next == '/') => {
                while chars.next_if(|(_, next)| *next != '\n').is_some() {}
            }
            '(' | '[' | '{' => depth += 1,
            ',' if depth == 0 => return &text[..at],
            ')' | ']' | '}' => {
                if depth == 0 {
                    return &text[..at];
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    text
}

static PYDANTIC_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r"(?m)^(?:\t| {2,4})([A-Za-z_]\w*)[ \t]*:[ \t]*([^=\n#]+)(=.*)?$")
});

/// Classes with typed fields that are not read from the environment.
const NOT_SETTINGS: &[&str] = &["BaseModel", "Enum", "NamedTuple", "Protocol", "TypedDict"];

/// `database_url: str` in a pydantic settings class has no default, so it is required.
fn pydantic_fields(text: &str, found: &mut Vec<(String, bool, usize)>) {
    if !text.contains("BaseSettings") {
        return;
    }
    for captures in PYDANTIC_FIELD.captures_iter(text) {
        let Some(name) = captures.get(1) else {
            continue;
        };
        if !in_settings_class(&text[..name.start()]) {
            continue;
        }
        let default = captures.get(3).map(|default| default.as_str());
        let required = match default.map(|text| text.trim_start_matches('=').trim()) {
            None => true,
            Some(field) if field.starts_with("Field(") => {
                if field.starts_with("Field(...") {
                    true
                } else if field.contains("default") {
                    false
                } else {
                    // The default may be on another line.
                    continue;
                }
            }
            Some(_) => false,
        };
        found.push((name.as_str().to_ascii_uppercase(), required, name.start()));
    }
}

/// Whether the last class that starts in `before` has a base class that may be a settings class.
fn in_settings_class(before: &str) -> bool {
    let class = before
        .rfind("\nclass ")
        .map(|at| &before[at + 1..])
        .or_else(|| before.starts_with("class ").then_some(before));
    let bases = class
        .and_then(|class| class.split_once(':'))
        .and_then(|(header, _)| header.split_once('('));
    bases.is_some_and(|(_, bases)| !NOT_SETTINGS.iter().any(|name| bases.contains(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// `NAME!` for required and `NAME?` for optional, with the line.
    fn found(path: &str, text: &str, wanted: &[&str]) -> Vec<String> {
        find_in_source(path, text, &names(wanted))
            .into_iter()
            .map(|need| {
                let mark = if need.required { '!' } else { '?' };
                format!("{}{mark}{}", need.variable, need.line)
            })
            .collect()
    }

    #[test]
    fn follows_validators_with_a_name() {
        let text = "\
const flag = z
  .string()
  .default('')
  .transform((value) => value === 'true');

export const ids: z.ZodType = flag.refine((value) => value.length > 0, {
  message: 'none',
});
const port = z.coerce.number()
const later = z.string().optional()

const schema = z.object({
  FLAG: flag,
  IDS: ids, // a list
  PORT: port,
  SIZE: port.default(3),
  HOST: imported.default('localhost'),
  OTHER: imported,
});
const env = schema.parse(process.env);
export const shown = {
  SHOWN: env.SHOWN,
};
";
        let wanted = ["FLAG", "IDS", "PORT", "SIZE", "HOST", "OTHER", "SHOWN"];
        assert_eq!(
            found("env.ts", text, &wanted),
            ["FLAG?13", "IDS?14", "PORT!15", "SIZE?16", "HOST?17"]
        );
    }

    #[test]
    fn finds_checks_that_stop_the_app() {
        let text = "\
import x from 'x';
if (!process.env.AUTH_SECRET) throw new Error(\"Set AUTH_SECRET\");
if (!process.env.A_KEY || !process.env['B_KEY']) {
  console.error('missing');
  process.exit(1);
}
if (process.env.SMTP_HOST && !process.env.SMTP_PORT) throw new Error('SMTP_PORT');
if (!process.env.EMAIL_FROM) {
  console.warn('EMAIL_FROM is not set');
}
const uri = process.env.MONGODB_URI;
if (!uri) {
  throw new Error('Please add MONGODB_URI');
}
function later() {
  if (!process.env.LAZY_KEY) throw new Error('LAZY_KEY');
}
const url = requireEnv('API_URL');
if (Boolean(id) !== Boolean(secret)) throw new Error('Set both PROXY_ID and PROXY_SECRET');
";
        let wanted = [
            "AUTH_SECRET",
            "A_KEY",
            "B_KEY",
            "SMTP_HOST",
            "SMTP_PORT",
            "EMAIL_FROM",
            "MONGODB_URI",
            "LAZY_KEY",
            "API_URL",
            "PROXY_ID",
        ];
        assert_eq!(
            found("next.config.ts", text, &wanted),
            [
                "AUTH_SECRET!2",
                "A_KEY!3",
                "B_KEY!3",
                "MONGODB_URI!12",
                "API_URL!18"
            ]
        );
    }

    #[test]
    fn reads_env_schemas() {
        let text = "\
export const env = createEnv({
  server: {
    DATABASE_URL: z.string().url(),
    // The auth secret, as `openssl` prints it.
    AUTH_SECRET:
      process.env.NODE_ENV === 'production'
        ? z.string().min(1)
        : z.string().min(1).optional(),
    LOG_LEVEL: z.enum(['info', 'debug']).default('info'),
    SALT: z.string({ error: (issue) => 'A salt, see: https://example.com' }),
    REGION: v.optional(v.string()),
  },
  runtimeEnv: { DATABASE_URL: process.env.DATABASE_URL },
});
";
        let wanted = ["DATABASE_URL", "AUTH_SECRET", "LOG_LEVEL", "SALT", "REGION"];
        assert_eq!(
            found("src/env.mjs", text, &wanted),
            [
                "DATABASE_URL!3",
                "AUTH_SECRET?5",
                "LOG_LEVEL?9",
                "SALT!10",
                "REGION?11"
            ]
        );
        let joi = "Joi.object({\n  PORT: Joi.number(),\n  KEY: Joi.string().required(),\n})\
                   .validate(process.env)\n";
        assert_eq!(found("env.js", joi, &["PORT", "KEY"]), ["PORT?2", "KEY!3"]);
        let envalid = "cleanEnv(process.env, {\n  KEY: str(),\n  \
                       PORT: port({ default: 3000 }),\n})";
        assert_eq!(
            found("env.ts", envalid, &["PORT", "KEY"]),
            ["KEY!2", "PORT?3"]
        );
        let other = "const labels = {\n  KEY: z.string(),\n}\n";
        assert_eq!(found("labels.ts", other, &["KEY"]), Vec::<String>::new());
    }

    #[test]
    fn reads_other_languages() {
        let django = "SECRET_KEY = os.environ[\"SECRET_KEY\"]\nDEBUG = env.bool(\"DEBUG\")\n\
                      HOST = env(\"HOST\", default=\"x\")\n";
        assert_eq!(
            found("settings.py", django, &["SECRET_KEY", "DEBUG", "HOST"]),
            ["SECRET_KEY!1", "DEBUG!2"]
        );
        let pydantic = "class Settings(BaseSettings):\n    database_url: str\n    \
                        port: int = 8000\n    api_key: str = Field(..., min_length=1)\n";
        assert_eq!(
            found("config.py", pydantic, &["DATABASE_URL", "PORT", "API_KEY"]),
            ["DATABASE_URL!2", "PORT?3", "API_KEY!4"]
        );
        let other_classes = "class Defaults(Protocol):\n    redis_user: str\n\n\n\
                             class Settings(BaseSettings):\n    redis_url: str\n\n    \
                             def dsn(self):\n        redis_dsn: str\n";
        let wanted = ["REDIS_USER", "REDIS_URL", "REDIS_DSN"];
        assert_eq!(found("config.py", other_classes, &wanted), ["REDIS_URL!6"]);
        let ruby = "a = ENV.fetch(\"A_KEY\")\nb = ENV.fetch(\"B_KEY\") { \"x\" }\n\
                    c = ENV.fetch(\"C_KEY\", 1)\n";
        assert_eq!(
            found("config/app.rb", ruby, &["A_KEY", "B_KEY", "C_KEY"]),
            ["A_KEY!1"]
        );
        let rust = "let url = env::var(\"API_URL\")\n    .expect(\"API_URL\");\n\
                    let port = env::var(\"PORT\").ok();\n";
        assert_eq!(
            found("src/main.rs", rust, &["API_URL", "PORT"]),
            ["API_URL!1"]
        );
        let compose = "services:\n  db:\n    environment:\n      A: ${DB_PASSWORD:?set it}\n      \
                       B: ${DB_NAME:-app}\n";
        assert_eq!(
            found("compose.yaml", compose, &["DB_PASSWORD", "DB_NAME"]),
            ["DB_PASSWORD!4"]
        );
    }

    #[test]
    fn reads_a_project_and_skips_tests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        };
        let check = |name: &str| format!("if (!process.env.{name}) throw new Error('{name}');\n");
        write("apps/web/next.config.ts", &check("WEB_KEY"));
        write("apps/web/lib/a.test.ts", &check("TEST_KEY"));
        write("scripts/deploy.ts", &check("SCRIPT_KEY"));
        write("node_modules/x/env.js", &check("DEP_KEY"));
        // No direct mention of the variable, so only the file name leads here.
        let schema = "const schema = z.object({\n  DB_URL: z.string(),\n});\n\
                      schema.parse(process.env);\n";
        write("packages/db/env.ts", schema);
        let optional = "z.object({\n  DB_URL: z.string().optional(),\n}).parse(process.env)";
        write("packages/api/env.ts", optional);

        let wanted = names(&["WEB_KEY", "TEST_KEY", "SCRIPT_KEY", "DEP_KEY", "DB_URL"]);
        let needs = find(root, &wanted).unwrap();
        let found: Vec<(&str, &str, bool)> = needs
            .values()
            .map(|need| (need.variable.as_str(), need.file.as_str(), need.required))
            .collect();
        assert_eq!(
            found,
            [
                ("DB_URL", "packages/db/env.ts", true),
                ("WEB_KEY", "apps/web/next.config.ts", true),
            ]
        );
    }
}
