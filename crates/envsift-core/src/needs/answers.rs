//! What the code does when a variable is not set: `if (process.env.DSN)`, `FLAG === "true"`.
//!
//! An answer is weaker than a default: often a feature is off then, and an example file should
//! still list the name. It says that nobody has to set the variable where the app is deployed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::{CHECK_LINES, defaults};
use crate::scanner::Usage;
use crate::schema::constant_regex;
use crate::tree::in_parallel;

/// The names among `usages` that the app goes on without: it asks somewhere whether the variable is
/// there and does not stop, or every read has an answer next to it.
pub fn answered<'a>(root: &Path, usages: &'a [Usage]) -> BTreeSet<&'a str> {
    let mut files: BTreeMap<&str, Vec<&'a Usage>> = BTreeMap::new();
    for usage in usages {
        files.entry(&usage.file).or_default().push(usage);
    }
    let paths: Vec<String> = files.keys().map(|file| (*file).to_owned()).collect();
    let found = in_parallel(&paths, 0, |file| {
        let usages = files.get(file)?;
        let bytes = fs::read(root.join(file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let names: BTreeSet<&str> = usages.iter().map(|it| it.variable.as_str()).collect();
        let answers = answers(&text);
        let reads = defaults::reads(&text, usages).into_iter();
        let reads = reads.map(|(usage, has_default)| {
            let name = usage.variable.as_str();
            (name, has_default || answers.contains(&(name, usage.line)))
        });
        Some((questions(&text, &names), reads.collect::<Vec<_>>()))
    });
    let mut read = BTreeSet::new();
    let mut open = BTreeSet::new();
    let mut asked = BTreeSet::new();
    for (questions, reads) in found {
        for (name, stops) in questions {
            if stops {
                open.insert(name);
            } else {
                asked.insert(name);
            }
        }
        for (name, is_answered) in reads {
            read.insert(name);
            if !is_answered {
                open.insert(name);
            }
        }
    }
    read.retain(|name| asked.contains(name) || !open.contains(name));
    read
}

/// Where the text asks whether one of the names is there at all, and whether the app stops when it
/// is not.
fn questions<'n>(text: &str, names: &BTreeSet<&'n str>) -> BTreeSet<(&'n str, bool)> {
    let renamed = RENAMED.captures_iter(text).filter_map(|captures| {
        let name = names.get(captures.name("name")?.as_str())?;
        Some((captures.name("other")?.as_str(), *name))
    });
    let renamed: BTreeMap<&str, &'n str> = renamed.collect();
    let mut found = BTreeSet::new();
    for pattern in QUESTIONS {
        for captures in pattern.captures_iter(text) {
            let Some(word) = captures.name("name") else {
                continue;
            };
            let known = names.get(word.as_str());
            if let Some(name) = known.or_else(|| renamed.get(word.as_str())) {
                found.insert((*name, stops(text, word.start())));
            }
        }
    }
    found
}

/// Whether the name at `at` is in a condition, and an error or an exit follows.
fn stops(text: &str, at: usize) -> bool {
    let start = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let mut lines = text[start..].lines().take(CHECK_LINES);
    let is_open = text[..at].rfind("if (").is_some_and(|condition| {
        let condition = &text[condition..at];
        condition.matches('(').count() > condition.matches(')').count()
    });
    let line = text[start..].lines().next().unwrap_or_default();
    (is_open || CONDITION.is_match(line)) && lines.any(|line| STOP.is_match(line))
}

/// Names with an answer next to a read, with their line.
fn answers(text: &str) -> BTreeSet<(&str, usize)> {
    let mut found = BTreeSet::new();
    for pattern in [&COMPARED, &CHAINED, &OUTER] {
        for captures in pattern.captures_iter(text) {
            if let Some(name) = captures.name("name") {
                let line = text[..name.start()].matches('\n').count() + 1;
                found.insert((name.as_str(), line));
            }
        }
    }
    found
}

/// What stands before a name: `process.env.`, `env["`, `os.getenv("`, `std::env::var("`.
macro_rules! path {
    () => {
        r#"(?:[\w$]+(?:\??\.|::))*(?:[\w$]+(?:\?\.)?[\[(]\s*["'`])?"#
    };
}

/// The name, and the quote and bracket that close it: `X`, `X"]`.
macro_rules! name {
    () => {
        r#"(?P<name>[A-Za-z_]\w*)["'`]?\s*\]?"#
    };
}

/// `const dsn = process.env.DSN;`, `dsn = os.getenv("DSN")`, `const dsn = env.DSN?.trim();`.
static RENAMED: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"(?m)(?P<other>[A-Za-z_]\w*)(?:\s*:\s*[\w |]+)?\s*:?=\s*",
        path!(),
        name!(),
        r"\s*\)?!?(?:\?\.\w+\([^()\n]*\))*\s*(?:;|$)",
    ))
});

static QUESTIONS: &[&LazyLock<Regex>] = &[&IF, &NOT, &AND, &LAST, &CHOICE, &NOTHING, &KNOWN, &IN];

/// `if (X)`, `if not X:`, `start if X`.
static IF: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"(?m)\b(?:if|elif|unless|while)\b\s*\(?\s*(?:not\s+)?",
        path!(),
        name!(),
        r"\s*\)?\s*(?:\)|:|\{|and\b|or\b|&&|\|\||$)",
    ))
});

/// `!X`, `!!X`.
static NOT: LazyLock<Regex> = LazyLock::new(|| constant_regex(concat!(r"!\s*", path!(), name!())));

/// `X && ...`.
static AND: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(concat!(path!(), name!(), r"\s*\)?!?\s*&&")));

/// `... && X)`.
static LAST: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"(?m)&&\s*\(?\s*",
        path!(),
        name!(),
        r"\s*(?:[);{]|$)",
    ))
});

/// `X ? a : b`. `X?: string` is a type.
static CHOICE: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(concat!(path!(), name!(), r"\s*\)?\s*\?\s*[^\s.?:,)=]")));

/// `X !== undefined`, `X is None`, `X != ""`.
static NOTHING: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        path!(),
        name!(),
        r#"\s*\)?\s*(?:[!=]==?\s*(?:(?:undefined|null|nil)\b|""|'')|is\s+(?:not\s+)?None\b)"#,
    ))
});

/// `Boolean(X)`, `typeof X`, `os.LookupEnv("X")`, `ENV.key?("X")`, `if let Ok(x) = env::var("X")`.
static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"(?:\b(?:Boolean|bool|isset|empty|has|has_key|key\?|LookupEnv)\s*\(",
        r"|\btypeof\b|\b(?:Ok|Some)\([\w ]+\)\s*=)\s*",
        path!(),
        r#"["'`]?"#,
        name!(),
    ))
});

/// `"X" in os.environ`, `"X" not in env`.
static IN: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"["'](?P<name>[A-Za-z_]\w*)["']\s+(?:not\s+)?in\s+[\w.]*env"#)
});

/// `X === "true"`, `os.getenv("X", "").lower() == "1"`.
static COMPARED: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"\b(?P<name>[A-Z][A-Z0-9_]+)\b["'`]?(?:\s*,\s*["'][^"'\n]*["'])?"#,
        r#"[^;,\n=!<>|&?${}]{0,40}[!=]==?\s*(?:["'`\d]|(?i:true|false)\b)"#,
    ))
});

/// `X?.split(",")`, `X ?? null`.
static CHAINED: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"\b(?P<name>[A-Z][A-Z0-9_]+)\b["'`]?\]?"#,
        r"(?:\?\.|\s*(?:\?\?|\|\|)\s*(?:null|undefined)\b)",
    ))
});

/// `parseInt(X ?? "", 10) || 30`, where the default follows after a call.
static OUTER: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"\b(?P<name>[A-Z][A-Z0-9_]+)\b["'`]?\]?\s*(?:\?\?|\|\|)\s*(?:""|''|``)"#,
        r#"[^;\n()]*\)(?:\.\w+\(\))*\s*(?:\?\?|\|\|)\s*(?:["'`][^"'`]|[\w$(\[])"#,
    ))
});

static CONDITION: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\b(?:if|elif|unless|LookupEnv|let\s+(?:Ok|Some))\b"));

static STOP: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r"\b(?:throw|raise|Errorf|errors\.New)\b",
        r"|\b(?:exit|abort|die|panic|[Ff]atal\w*)!?\(",
    ))
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::scan_source;

    /// Checks whether the app goes on without `X_KEY`.
    fn check(path: &str, texts: &[&str], expected: bool) {
        let dir = tempfile::tempdir().unwrap();
        for text in texts {
            fs::write(dir.path().join(path), text).unwrap();
            let usages = scan_source(path, text);
            assert!(usages.iter().any(|it| it.variable == "X_KEY"), "{text}");
            let answered = answered(dir.path(), &usages);
            assert_eq!(answered.contains("X_KEY"), expected, "{text}");
        }
    }

    #[test]
    fn finds_answers() {
        let ts = [
            "if (process.env.X_KEY) {\n  start(process.env.X_KEY);\n}\n",
            "if (!process.env.X_KEY) return;\nuse(process.env.X_KEY);\n",
            "const on = !!process.env.X_KEY;\nuse(process.env.X_KEY);\n",
            "const on = Boolean(process.env.X_KEY);\n",
            "if (a && process.env.X_KEY) use(process.env.X_KEY);\n",
            "if (process.env.X_KEY && a) use(process.env.X_KEY);\n",
            "const a = process.env.X_KEY ? on(process.env.X_KEY) : off;\n",
            "const a = process.env.X_KEY\n  ? on(process.env.X_KEY)\n  : off;\n",
            "const has = process.env.X_KEY !== undefined;\n",
            "const has = typeof process.env.X_KEY === kind;\n",
            "const key = process.env.X_KEY;\nif (!key) return;\nuse(key);\n",
            "const on = process.env.X_KEY === \"true\";\n",
            "const on = process.env[\"X_KEY\"] !== '1';\n",
            "const list = process.env.X_KEY?.split(\",\");\n",
            "this.key = a ?? process.env.X_KEY ?? null;\n",
            "const a = parseInt(process.env.X_KEY ?? \"\", 10) || 30;\n",
        ];
        check("a.ts", &ts, true);
        let py = [
            "if os.getenv(\"X_KEY\"):\n    use(os.environ[\"X_KEY\"])\n",
            "if not os.environ.get(\"X_KEY\"):\n    return\n",
            "key = os.getenv(\"X_KEY\")\nif key is None:\n    return\n",
            "on = os.getenv(\"X_KEY\", \"\").lower() == \"true\"\n",
            "if \"X_KEY\" in os.environ:\n    use(os.environ[\"X_KEY\"])\n",
        ];
        check("a.py", &py, true);
        let go = [
            "if key, ok := os.LookupEnv(\"X_KEY\"); ok {\n\tuse(key)\n}\n",
            "if os.Getenv(\"X_KEY\") != \"\" {\n\tuse()\n}\n",
        ];
        check("a.go", &go, true);
        let rs = ["if let Ok(key) = std::env::var(\"X_KEY\") {\n    set(key);\n}\n"];
        check("a.rs", &rs, true);
        let rb = ["start if ENV[\"X_KEY\"]\n"];
        check("a.rb", &rb, true);
    }

    #[test]
    fn a_plain_read_and_a_stop_are_no_answer() {
        let ts = [
            "const stripe = new Stripe(process.env.X_KEY);\n",
            "const stripe = new Stripe(process.env.X_KEY!);\n",
            "const stripe = new Stripe(process.env.X_KEY || \"\");\n",
            "const key = process.env.X_KEY;\nuse(key);\n",
            "interface Env { X_KEY?: string }\nuse(process.env.X_KEY);\n",
            "if (!process.env.X_KEY) {\n  throw new Error(\"X_KEY\");\n}\n",
            "if (!process.env.X_KEY) process.exit(1);\n",
            "const key = process.env.X_KEY;\nif (!key) {\n  throw new Error();\n}\n",
            "if (process.env.X_KEY !== given) deny();\n",
            "const on = process.env.X_KEY === \"a\";\nuse(process.env.X_KEY);\n",
            "if (\n  !process.env.X_KEY ||\n  !a\n) {\n  throw new Error();\n}\n",
            "const key = process.env.X_KEY?.trim();\nif (!key) throw new Error();\n",
            "sign(process.env.X_KEY, mode === \"a\");\n",
            "const url = `${process.env.X_KEY}${mode === \"a\" ? \"?tls=true\" : \"\"}`;\n",
        ];
        check("a.ts", &ts, false);
        let py = [
            "if os.environ[\"X_KEY\"] == given:\n    allow()\n",
            "client = Client(os.getenv(\"X_KEY\"))\n",
            "if not os.getenv(\"X_KEY\"):\n    raise ValueError()\n",
        ];
        check("a.py", &py, false);
        let go = [
            "key, ok := os.LookupEnv(\"X_KEY\")\nif !ok {\n\tpanic(\"X_KEY\")\n}\n",
            "if os.Getenv(\"X_KEY\") == \"\" {\n\tlog.Fatal(\"X_KEY\")\n}\n",
        ];
        check("a.go", &go, false);
    }
}
