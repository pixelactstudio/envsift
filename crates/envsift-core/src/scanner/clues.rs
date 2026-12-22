//! Mentions that only count together with the other files of a project.
//!
//! `requireEnv("API_KEY")` reads a variable when `requireEnv` is a function that reads
//! `process.env[name]`, and that is mostly in another file. `env.DB` in a Cloudflare Worker is a
//! variable or a database, and only a type, `wrangler.toml` or another line tells which.

use std::collections::{BTreeMap, HashSet};

use super::{Unreadable, Usage};

/// Languages that the scanner cannot read: file extension, name, and what reads the env in them.
const FOREIGN: &[(&str, &str, &[&str])] = &[
    (
        "dart",
        "Dart",
        &["Platform.environment", "fromEnvironment(", "dotenv"],
    ),
    ("scala", "Scala", &["sys.env", "getenv("]),
    (
        "swift",
        "Swift",
        &["processInfo.environment", "getenv(", "Environment.get("],
    ),
];

/// What has to be true in the rest of the project before a mention counts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Condition {
    /// This function reads the variable whose name it gets.
    Helper(String),
    /// The name does not belong to a database or another binding of a Worker.
    NotBinding,
}

/// What one file holds.
#[derive(Debug, Default)]
pub(super) struct Source {
    pub(super) usages: Vec<Usage>,
    /// Mentions that count when the condition is true.
    pub(super) open: Vec<(Condition, Usage)>,
    /// Functions that read the variable whose name they get.
    pub(super) helpers: Vec<String>,
    /// Names of databases and other bindings of a Worker.
    pub(super) bindings: Vec<String>,
}

/// What all files together say.
#[derive(Debug, Default)]
pub(super) struct Clues {
    usages: Vec<Usage>,
    open: Vec<(Condition, Usage)>,
    helpers: HashSet<String>,
    bindings: HashSet<String>,
    /// Files in languages that the scanner cannot read.
    foreign: BTreeMap<&'static str, Vec<String>>,
}

impl Clues {
    pub(super) fn add(&mut self, source: Source) {
        self.usages.extend(source.usages);
        self.open.extend(source.open);
        self.helpers.extend(source.helpers);
        self.bindings.extend(source.bindings);
    }

    pub(super) fn add_foreign(&mut self, language: &'static str, path: &str) {
        self.foreign
            .entry(language)
            .or_default()
            .push(path.to_owned());
    }

    /// The mentions that count, and one line for each language that the scanner cannot read.
    pub(super) fn finish(self) -> (Vec<Usage>, Vec<Unreadable>) {
        let mut open = self.open;
        open.retain(|(condition, usage)| match condition {
            Condition::Helper(function) => self.helpers.contains(function),
            Condition::NotBinding => !self.bindings.contains(&usage.variable),
        });
        let mut usages = self.usages;
        usages.extend(open.into_iter().map(|(_, usage)| usage));
        let foreign = self.foreign.into_iter().filter_map(|(language, files)| {
            let others = match files.len() - 1 {
                0 => String::new(),
                1 => ", like 1 other file".to_owned(),
                count => format!(", like {count} other files"),
            };
            Some(Unreadable {
                file: files.into_iter().min()?,
                reason: format!("{language}, which envsift cannot read{others}"),
            })
        });
        (usages, foreign.collect())
    }
}

/// The language of a file by its name when the scanner cannot read it.
pub(super) fn foreign_language(path: &str) -> Option<&'static str> {
    let (_, extension) = path.rsplit_once('.')?;
    let mut foreign = FOREIGN.iter();
    let found = foreign.find(|(known, ..)| *known == extension);
    found.map(|(_, language, _)| *language)
}

/// Whether a file in one of these languages reads the env at all.
pub(super) fn mentions_env(language: &str, text: &str) -> bool {
    let mut foreign = FOREIGN.iter();
    foreign.any(|(_, name, reads)| *name == language && reads.iter().any(|it| text.contains(it)))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::scanner::{ScanOptions, scan, scan_source};

    fn files(folder: &Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else {
                found.push(path);
            }
        }
    }

    /// `file:line NAME` for every `reads: NAME, NAME` in a comment of the samples. It is about its
    /// own line, and `reads below:` about the next one.
    fn labels(root: &Path) -> Vec<String> {
        let mut paths = Vec::new();
        files(root, &mut paths);
        let mut labels = Vec::new();
        for path in paths {
            let file = path.strip_prefix(root).unwrap().to_string_lossy();
            let file = file.replace('\\', "/");
            for (index, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
                let same = line
                    .split_once(" reads: ")
                    .map(|(_, names)| (index + 1, names));
                let below = line.split_once(" reads below: ");
                let below = below.map(|(_, names)| (index + 2, names));
                if let Some((line, names)) = same.or(below) {
                    let names = names.split(',').map(str::trim);
                    labels.extend(names.map(|name| format!("{file}:{line} {name}")));
                }
            }
        }
        labels.sort();
        labels
    }

    #[test]
    fn finds_what_the_samples_say_and_nothing_else() {
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scanner");
        for (sample, count) in [
            ("go-config", 15),
            ("helpers", 4),
            ("hono-worker", 7),
            ("nest-app", 4),
            ("spring-app", 10),
        ] {
            let root = samples.join(sample);
            let result = scan(&root, &ScanOptions::default()).unwrap();
            let usages = result.usages.iter();
            let mut found: Vec<String> = usages
                .map(|usage| format!("{}:{} {}", usage.file, usage.line, usage.variable))
                .collect();
            found.sort();
            assert_eq!(found, labels(&root), "{sample}");
            assert_eq!(found.len(), count, "{sample}");
        }
    }

    #[test]
    fn says_which_languages_it_cannot_read() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scanner/mobile-app");
        let result = scan(&root, &ScanOptions::default()).unwrap();
        let unreadable = |file: &str, reason: &str| Unreadable {
            file: file.to_owned(),
            reason: reason.to_owned(),
        };
        // One file of the app does not read the env.
        let expected = [
            unreadable("Launcher.swift", "Swift, which envsift cannot read"),
            unreadable("lib/config.dart", "Dart, which envsift cannot read"),
        ];
        assert_eq!(result.unreadable, expected);

        let mut clues = Clues::default();
        for path in ["b.swift", "a.swift", "c.swift"] {
            clues.add_foreign("Swift", path);
        }
        let reason = "Swift, which envsift cannot read, like 2 other files";
        assert_eq!(clues.finish().1, [unreadable("a.swift", reason)]);
    }

    #[test]
    fn helpers_only_count_when_they_read_the_env() {
        let cases = [
            ("const f = name => process.env[name]\nf('A')", "A"),
            (
                "const f = async (name) => {\n  g()\n  return process.env[name]!\n}\nf(`A`)",
                "A",
            ),
            (
                "export function f<T>(name: T): string { return Bun.env[name] }\nf<X>('A')",
                "A",
            ),
            (
                "const f = (name: string) => (process.env as Any)[name]\nf('A')",
                "A",
            ),
            ("const f = (name) => Deno.env.get(name)\nf('A')", "A"),
            (
                "const f = (name) => process.env[name]\nf<Map<string, X>>( 'A', 1) > ('B')",
                "A",
            ),
            // Another parameter, another function and a name that is not known.
            ("const f = (kind, name) => process.env[name]\nf('A', b)", ""),
            (
                "const f = (name) => name\nconst g = (name) => process.env[name]\nf('A')",
                "",
            ),
            (
                "const f = (name) => process.env[name]\nx.f('A'); f(A); f('a')",
                "",
            ),
            ("import { f } from './f'\nprocess.env.B; f('A')", "B"),
        ];
        for (text, expected) in cases {
            let usages = scan_source("a.ts", text);
            let names: Vec<&str> = usages.iter().map(|usage| usage.variable.as_str()).collect();
            assert_eq!(names.join(" "), expected, "{text}");
        }
    }
}
