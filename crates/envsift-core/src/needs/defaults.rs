//! Defaults next to a read, such as `process.env.PORT ?? "3000"` and `os.getenv("PORT", "3000")`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::Need;
use crate::scanner::{Language, Scope, Usage};
use crate::schema::constant_regex;
use crate::tree::in_parallel;

/// How many alternatives are followed, as in `A ?? B ?? "x"`.
const MAX_ALTERNATIVES: usize = 5;

/// Lines before and after a read in which its call starts and its default can stand.
const LINES_BEFORE: usize = 3;
const LINES_AFTER: usize = 12;

/// The names among `usages` that have a default everywhere the app reads them, with the first
/// read. One read without a default still needs the variable.
pub(super) fn find<'a>(root: &Path, usages: impl Iterator<Item = &'a Usage>) -> Vec<Need> {
    let mut files: BTreeMap<&str, Vec<&Usage>> = BTreeMap::new();
    for usage in usages.filter(|usage| usage.scope() == Scope::App) {
        files.entry(&usage.file).or_default().push(usage);
    }
    let paths: Vec<String> = files.keys().map(|file| (*file).to_owned()).collect();
    let found = in_parallel(&paths, 0, |file| {
        let bytes = fs::read(root.join(file)).unwrap_or_default();
        Some(reads(&String::from_utf8_lossy(&bytes), files.get(file)?))
    });
    let mut found: Vec<(&Usage, bool)> = found.into_iter().flatten().collect();
    found.sort_by_key(|&(usage, _)| (usage.file.as_str(), usage.line));
    // `None` once a read has no default.
    let mut names: BTreeMap<&str, Option<&Usage>> = BTreeMap::new();
    for (usage, has_default) in found {
        let first = names.entry(&usage.variable).or_insert(Some(usage));
        if !has_default {
            *first = None;
        }
    }
    let optional = names.into_values().flatten();
    optional
        .map(|usage| Need {
            variable: usage.variable.clone(),
            required: false,
            required_in_production: false,
            file: usage.file.clone(),
            line: usage.line,
        })
        .collect()
}

/// Which of the usages in one file read a variable, and whether there is a default next to it.
pub(super) fn reads<'a>(text: &str, usages: &[&'a Usage]) -> Vec<(&'a Usage, bool)> {
    let Some(language) = usages.first().and_then(|it| Language::detect(&it.file)) else {
        return Vec::new();
    };
    let sets_variables = matches!(
        language,
        Language::Dockerfile
            | Language::GithubActions
            | Language::Kubernetes
            | Language::Toml
            | Language::Vercel
            | Language::Wrangler
    );
    if sets_variables {
        return Vec::new();
    }
    let breaks = text.match_indices('\n').map(|(at, _)| at + 1);
    let starts: Vec<usize> = std::iter::once(0).chain(breaks).collect();
    let defaults = defaults(language, text, &starts, usages);
    let lines: Vec<&str> = text.lines().collect();
    // In a Compose file `NAME: value` sets a variable and `${NAME}` reads one. Without a value the
    // container gets an empty string, so a default in the code does not help there.
    let is_read = |usage: &&Usage| {
        let line = lines.get(usage.line - 1).copied().unwrap_or_default();
        let mut names = COMPOSE_NAME.captures_iter(line).filter_map(|it| it.get(1));
        language != Language::Compose || names.any(|name| name.as_str() == usage.variable)
    };
    let reads = usages.iter().copied().filter(is_read);
    // The struct around a Go field can give its name a prefix.
    let has_prefix = |usage: &Usage| {
        let mut tags = defaults.iter().filter(|(_, line)| *line == usage.line);
        language == Language::Go && tags.any(|(name, _)| usage.variable.ends_with(name))
    };
    reads
        .map(|usage| {
            let place = (usage.variable.as_str(), usage.line);
            (usage, defaults.contains(&place) || has_prefix(usage))
        })
        .collect()
}

static COMPOSE_NAME: LazyLock<Regex> = LazyLock::new(|| constant_regex(r"\$\{?([A-Za-z_]\w*)"));

/// The parts of a text that can say something about one of the usages. `starts` has the place of
/// every line.
fn parts(text: &str, starts: &[usize], usages: &[&Usage]) -> Vec<Range<usize>> {
    let mut lines: Vec<usize> = usages.iter().map(|usage| usage.line).collect();
    lines.sort_unstable();
    let mut found: Vec<Range<usize>> = Vec::new();
    for line in lines {
        let place = |line: usize| starts.get(line).copied().unwrap_or(text.len());
        let start = place(line.saturating_sub(1 + LINES_BEFORE));
        let end = place(line + LINES_AFTER);
        match found.last_mut() {
            Some(last) if start <= last.end => last.end = end,
            _ => found.push(start..end),
        }
    }
    found
}

/// Names with a default behind them, with their line. Only close to `usages`: these patterns look
/// at every word.
fn defaults<'t>(
    language: Language,
    text: &'t str,
    starts: &[usize],
    usages: &[&Usage],
) -> BTreeSet<(&'t str, usize)> {
    let patterns: &[&LazyLock<Regex>] = match language {
        Language::Compose | Language::Shell => &[&SHELL],
        Language::Go => &[&GO, &GO_TAG, &ARGUMENT],
        Language::Java | Language::Kotlin => &[&OPERATOR, &ARGUMENT, &SPRING],
        Language::Spring => &[&SPRING],
        Language::Ruby => &[&OPERATOR, &ARGUMENT, &RUBY_BLOCK],
        Language::Rust => &[&RUST, &ARGUMENT],
        Language::Python => &[&OPERATOR, &ARGUMENT, &PYTHON_FALLBACK],
        _ => &[&OPERATOR, &ARGUMENT],
    };
    let mut found = BTreeSet::new();
    let parts = parts(text, starts, usages);
    for (pattern, part) in patterns
        .iter()
        .flat_map(|pattern| parts.iter().map(move |part| (pattern, part)))
    {
        let mut from = part.start;
        while let Some(captures) = pattern.captures_at(&text[..part.end], from) {
            let (Some(all), Some(name)) = (captures.get(0), captures.name("name")) else {
                break;
            };
            from = all.end();
            let default = &text[all.end()..];
            let is_shell = matches!(language, Language::Compose | Language::Shell);
            let has_default = if captures.name("tag").is_some() {
                true
            } else if is_shell || captures.name("placeholder").is_some() {
                !SHELL_NOTHING.is_match(default)
            } else {
                captures.name("not").is_none() && is_value(default, name.as_str())
            };
            if has_default {
                let line = starts.partition_point(|start| *start <= name.start());
                found.insert((name.as_str(), line));
            }
        }
    }
    found
}

/// `NAME ?? `, `NAME"] || `, `NAME") or `, `NAME = ` in a pattern, and what often stands between:
/// `NAME?.trim() || `, `Number(process.env.NAME) || `. With `!NAME || other` nothing is a default.
static OPERATOR: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"(?:(?P<not>!)[\w$.?]*(?:\[\s*["'`])?)?"#,
        r#"(?-u:\b)(?P<name>[A-Za-z_][A-Za-z0-9_]*)["'`]?\s*[\])]?!?"#,
        r"(?:\s*\?\.\w+\([^()\n]*\))*(?:\s*(?:,\s*10\s*)?\))?(?:\s*:\s*[\w$]+)?",
        r"\s*(?:\?\?=?|\|\|=?|\?:|or\b|=)\s*",
    ))
});

/// `getenv("NAME", `, `ENV.fetch("NAME", `, `env.bool("NAME", default=`, and a getter of the app
/// itself: `getEnv("NAME", `. The second argument of `requireEnv("NAME", ` is a message.
static ARGUMENT: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"(?-u:\b)(?:get|fetch|setdefault|pop|config",
        r"|(?:\w*(?P<not>[Rr]equire|[Aa]ssert|[Mm]ust|[Ee]nsure))?\w*[Ee]nv\w*(?:\.\w+)?)",
        r#"\s*(?:<[^()]*?>)?\s*\(?\s*["'`](?P<name>[A-Za-z_][A-Za-z0-9_]*)["'`]\s*,\s*"#,
        r"(?:[^()]*?\bdefault\s*=\s*)?",
    ))
});

/// `os.environ.get("NAME", base_url)`: another value of the code takes its place.
static PYTHON_FALLBACK: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"\b(?:environ\.get|getenv)\(\s*["'](?P<name>[A-Za-z_]\w*)["']\s*,\s*"#,
        r"(?P<tag>[a-z_]\w*)(?:\.\w+)*\s*,?\s*\)",
    ))
});

/// `ENV.fetch("NAME") { `.
static RUBY_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"\bfetch\(\s*["'](?P<name>[A-Za-z_]\w*)["']\s*\)\s*(?:\{|do\b)\s*"#)
});

/// `env::var("NAME").unwrap_or_else(|_| `, also with other calls between.
static RUST: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#""(?P<name>[A-Za-z_]\w*)"\s*\)[^;,{}]*?"#,
        r"\.(?:unwrap_or|map_or)(?:_else)?\(\s*(?:\|[^|]*\|\s*)?",
    ))
});

/// `cmp.Or(os.Getenv("NAME"), `.
static GO: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"\bcmp\.Or\(\s*os\.Getenv\(\s*"(?P<name>[A-Za-z_]\w*)"\s*\)\s*,\s*"#)
});

/// `env:"NAME" envDefault:"x"`, `env:"NAME" env-default:"x"`, `envconfig:"NAME" default:"x"` and
/// `env:"NAME, default=x"`.
static GO_TAG: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"\b(?:env|envconfig):"(?P<name>[A-Za-z_]\w*)"#,
        r#"(?:"[^`\n]*\b(?:envDefault|env-default|default):"|[^"\n]*\bdefault=)(?P<tag>[^"\s])"#,
    ))
});

/// `${NAME:` of Spring.
static SPRING: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\$\{(?P<name>[A-Z]\w*)(?P<placeholder>:)"));

/// `${NAME:-` and its relatives.
static SHELL: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\$\{(?P<name>[A-Za-z_]\w*):?[-=]"));

/// The rest of `${NAME:-}`, `${NAME:-""}`, `${NAME:-$OTHER}` and `${NAME:-${OTHER:-}}`.
static SHELL_NOTHING: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r#"^["']?(?:\$\w+|\$\{\w+(?::?-["']*)?\})?["']?\}"#));

/// Whether `text` starts with something that takes the place of the variable `name`: a literal
/// that is not empty, a constant or anything called `default`. Other names and calls may have no
/// value either, or stop the app.
fn is_value(mut text: &str, name: &str) -> bool {
    for _ in 0..MAX_ALTERNATIVES {
        if let Some(call) = CONVERSION.find(text) {
            text = &text[call.end()..];
        }
        if NOTHING.is_match(text) {
            return false;
        }
        if VALUE.is_match(text) {
            // `get("API_URL", "API_URL")` only says what is missing.
            let inner = text.trim_start_matches(['"', '\'', '`']);
            let rest = inner.strip_prefix(name);
            let is_itself = rest.is_some_and(|rest| rest.starts_with(['"', '\'', '`']));
            return !is_itself;
        }
        let Some(alternative) = ALTERNATIVE.find(text) else {
            return false;
        };
        text = &text[alternative.end()..];
    }
    false
}

/// `str(`, `Number(` and plain brackets around a value.
static CONVERSION: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"^(?:(?:str|int|float|bool|Path|String::from|String|Number|parseInt|parseFloat)?",
        r"\(\s*)+",
    ))
});

static NOTHING: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"^(?:[bfru]{0,2}(?:""|''|``)|\[\s*\]|(?i:null|nil|none|undefined)\b)"#)
});

static VALUE: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"^(?:[bfruBFRU]{0,2}["'`]|-?\.?\d|(?:true|false|True|False)\b|\["#,
        r"|!?[A-Z][A-Z0-9_]+(?:$|[^\w.(\[])|[\w$.:]*(?i:default))",
    ))
});

/// `process.env.OTHER ?? ` and `os.getenv("OTHER", `.
static ALTERNATIVE: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"^(?:[\w$.?!:]+?(?:[\[(]\s*["']\w+["']\s*[\])])?!?\s*(?:\?\?|\|\||\?:|or\b)\s*"#,
        r#"|[\w.]*(?:get|getenv|get_env|fetch|env)\(\s*["']\w+["']\s*,\s*)"#,
    ))
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{UsageContext, scan_source};

    /// `NAME` for a read with a default and `NAME!` for one without.
    fn found(path: &str, text: &str) -> String {
        let usages = scan_source(path, text);
        let reads = reads(text, &usages.iter().collect::<Vec<_>>());
        let names = reads.into_iter().map(|(usage, has_default)| {
            let mark = if has_default { "" } else { "!" };
            format!("{}{mark}", usage.variable)
        });
        names.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn finds_defaults_far_down_in_a_file() {
        let (space, code) = ("\n".repeat(60), "f(1);\n".repeat(60));
        let text = format!("{space}process.env.A ??\n  'x';\n{code}process.env.B;\nB = 'x';\n");
        assert_eq!(found("a.js", &text), "A B!");
    }

    #[test]
    fn finds_defaults_in_javascript() {
        let cases = [
            ("process.env.A ?? '3000'", "A"),
            ("process.env['A'] || 3000", "A"),
            ("process.env.A! || `http://${host}`", "A"),
            ("process.env.A\n  ?? 'x'", "A"),
            ("process.env.A ??\n  'x'", "A"),
            ("Number(process.env.A) || 3000", "A"),
            ("parseInt(process.env.A, 10) || 3000", "A"),
            ("parseInt(process.env.A || '3000', 10)", "A"),
            ("(process.env.A ?? 'a,b').split(',')", "A"),
            ("process.env.A?.trim() || 'x'", "A"),
            ("process.env.A?.split(',') ?? ['x']", "A"),
            ("process.env.A || DEFAULT_PORT", "A"),
            ("process.env.A || !IS_HOSTED;", "A"),
            ("process.env.A ?? options.defaultPort", "A"),
            ("process.env.A ?? false", "A"),
            ("process.env.A ??= 'x'", "A"),
            ("process.env.A = 'x'", "A"),
            ("const { A = 'x', B: b = 'y', C } = process.env", "A B C!"),
            ("Deno.env.get('A') ?? 'x'", "A"),
            ("configService.get<string>('KEY', 'x')", "KEY"),
            (
                "const getEnv = (name, other) => process.env[name] ?? other\n\
                 getEnv('A', 'x') + getEnv('B')",
                "A B!",
            ),
            (
                "function requireEnv(name, hint) { return process.env[name] }\n\
                 requireEnv('A', 'Set A first')",
                "A!",
            ),
            // The last one decides.
            ("process.env.A ?? process.env.B ?? 'x'", "A B"),
            ("process.env.A || process.env.B", "A! B!"),
            ("process.env.A || process.env.B || ''", "A! B!"),
            // Nothing, in many ways.
            ("process.env.A || ''", "A!"),
            ("process.env.A ?? \"\"", "A!"),
            ("process.env.A ?? undefined", "A!"),
            ("process.env.A || null", "A!"),
            ("process.env.A ?? []", "A!"),
            // These may stop the app or have no value either.
            ("process.env.A ?? fail('A is not set')", "A!"),
            ("process.env.A || options.key", "A!"),
            ("process.env.A ?? 'A'", "A!"),
            // Not a default at all.
            ("process.env.A === 'x'", "A!"),
            ("if (!process.env.A || IS_TEST) return", "A!"),
            ("if (!process.env['A'] || 1) return", "A!"),
            ("f(process.env.A, 'x')", "A!"),
            ("const A = process.env.A", "A!"),
            ("process.env.A ? process.env.A : 'x'", "A!"),
        ];
        for (text, expected) in cases {
            assert_eq!(found("a.ts", text), expected, "{text}");
        }
    }

    #[test]
    fn finds_defaults_in_other_languages() {
        let cases = [
            ("a.py", "os.getenv('A', 'x')", "A"),
            ("a.py", "os.environ.get(\n    'A',\n    'x',\n)", "A"),
            ("a.py", "int(os.environ.get('A', 5))", "A"),
            ("a.py", "os.getenv('A') or 'x'", "A"),
            ("a.py", "os.getenv('A', str(DEFAULT_SIZE))", "A"),
            ("a.py", "os.getenv('A', os.getenv('B', 'x'))", "A B"),
            ("a.py", "os.getenv('A', os.getenv('B'))", "A! B!"),
            ("a.py", "env.bool('A', default=False)", "A"),
            ("a.py", "env('A', cast=str, default='x')", "A"),
            ("a.py", "os.environ['A'] = '1'", "A"),
            ("a.py", "os.getenv('A', '')", "A!"),
            ("a.py", "os.getenv('A', None)", "A!"),
            ("a.py", "os.environ.get('A', base_url)", "A"),
            ("a.py", "os.getenv('A', self.region)", "A"),
            ("a.py", "os.getenv('A', read())", "A!"),
            // The name itself only marks what is missing.
            ("a.py", "os.environ.get('A', 'A')", "A!"),
            ("a.py", "os.getenv('A')", "A!"),
            ("a.py", "os.environ['A'] == '1'", "A!"),
            ("a.rb", "ENV.fetch('A', 'x')", "A"),
            ("a.rb", "ENV.fetch 'A', 'x'", "A"),
            ("a.rb", "ENV.fetch('A') { 'x' }", "A"),
            ("a.rb", "ENV['A'] || 'x'", "A"),
            ("a.rb", "ENV['A'] ||= 'x'", "A"),
            ("a.rb", "ENV.fetch('A', nil)", "A!"),
            ("a.rb", "ENV.fetch('A')", "A!"),
            ("a.php", "<?php env('A', 'x');", "A"),
            ("a.php", "<?php getenv('A') ?: 'x';", "A"),
            ("a.php", "<?php $_ENV['A'] ?? 'x';", "A"),
            ("a.php", "<?php env('A');", "A!"),
            ("a.kt", "System.getenv(\"A\") ?: \"x\"", "A"),
            (
                "a.cs",
                "Environment.GetEnvironmentVariable(\"A\") ?? \"x\"",
                "A",
            ),
            (
                "a.cs",
                "Environment.GetEnvironmentVariable(\"A\") ?? throw new Exception()",
                "A!",
            ),
            ("a.exs", "System.get_env(\"A\", \"x\")", "A"),
            ("a.exs", "System.get_env(\"A\") || \"x\"", "A"),
            ("a.go", "cmp.Or(os.Getenv(\"A\"), \"x\")", "A"),
            ("a.go", "os.Getenv(\"A\")", "A!"),
            ("a.go", "A string `env:\"A\" envDefault:\"x\"`", "A"),
            ("a.go", "A string `env:\"A\" env-default:\"\"`", "A!"),
            ("a.go", "A string `env:\"A, default=x\"`", "A"),
            ("a.go", "A string `env:\"A,required\"`", "A!"),
            (
                "a.go",
                "type C struct {\n  A string `env:\"A\" envDefault:\"x\"`\n}\n\
                 type D struct {\n  C C `envPrefix:\"C_\"`\n}\n",
                "C_A",
            ),
            ("a.java", "@Value(\"${A:x}\") @Value(\"${B:}\")", "A B!"),
            (
                "application.yml",
                "a: ${A:${B:x}}\nb: ${C:${D}}",
                "A B C! D!",
            ),
            ("a.rs", "env::var(\"A\").unwrap_or(\"x\".into())", "A"),
            (
                "a.rs",
                "env::var(\"A\")\n    .ok()\n    .and_then(|it| it.parse().ok())\n    \
                 .unwrap_or(8080)",
                "A",
            ),
            (
                "a.rs",
                "env::var(\"A\").unwrap_or_else(|_| \"x\".to_owned())",
                "A",
            ),
            ("a.rs", "env::var(\"A\").unwrap_or_default()", "A!"),
            (
                "a.rs",
                "f(env::var(\"A\"), env::var(\"B\").unwrap_or(\"x\".into()))",
                "A! B",
            ),
            (
                "a.rs",
                "env::var(\"A\").unwrap_or_else(|_| { exit(1) })",
                "A!",
            ),
            ("schema.prisma", "url = env(\"A\")", "A!"),
        ];
        for (path, text, expected) in cases {
            assert_eq!(found(path, text), expected, "{text}");
        }
    }

    #[test]
    fn a_getter_of_the_app_can_take_a_default() {
        let cases = [
            ("a.ts", "getEnv('A', 'x')", true),
            ("a.ts", "getEnv<string>(\n  'A',\n  'x',\n)", true),
            ("a.go", "getEnv(\"A\", \"8080\")", true),
            ("a.rs", "env_or(\"A\", \"x\")", true),
            ("a.ts", "getEnv('A')", false),
            ("a.ts", "getEnv('A', '')", false),
            ("a.ts", "requireEnv('A', 'Set it')", false),
            ("a.go", "mustGetEnv(\"A\", \"Set it\")", false),
        ];
        for (path, text, expected) in cases {
            let before = text.split('A').next().unwrap_or_default();
            let usage = Usage {
                variable: "A".to_owned(),
                file: path.to_owned(),
                line: before.matches('\n').count() + 1,
                language: String::new(),
                context: UsageContext::Unknown,
            };
            assert_eq!(reads(text, &[&usage]), [(&usage, expected)], "{text}");
        }
    }

    #[test]
    fn finds_defaults_in_shell_and_compose() {
        let cases = [
            ("echo ${A:-x}", "A"),
            ("echo ${A-x}", "A"),
            ("echo ${A:-$HOME/x}", "A"),
            ("echo ${A:-${HOME}/x}", "A"),
            ("echo ${A:-$(date)}", "A"),
            ("echo ${A:-${B:-x}}", "A B"),
            ("echo ${A:-${B:-}}", "A! B!"),
            ("echo ${A:-$B}", "A! B!"),
            ("echo ${A:-}", "A!"),
            ("echo ${A:-\"\"}", "A!"),
            ("echo $A ${B}", "A! B!"),
        ];
        for (text, expected) in cases {
            assert_eq!(found("run.sh", text), expected, "{text}");
        }
        let compose = "services:\n  web:\n    environment:\n      PORT: 3000\n      \
                       A: ${B:-x}\n      C: ${C}\n";
        assert_eq!(found("compose.yaml", compose), "B C!");
        assert_eq!(found("Dockerfile", "ARG A\nENV B=$A\n"), "");
    }
}
