//! The secrets in env files. A value copied from them is a leak wherever it turns up, whatever
//! its format. Values stay in memory, are zeroized when dropped and are never printed.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use aho_corasick::{AhoCorasick, MatchKind};
use envsift_core::envfiles::environment_of;
use envsift_core::parser::parse;
use envsift_core::rules::rules;
use envsift_core::scrub::encoded_forms;
use zeroize::Zeroizing;

use super::detect::{self, ALLOW_MARKER, Detection, EnvUse, Found, Names};

/// Env files larger than this are not read.
const MAX_ENV_BYTES: u64 = 2 * 1024 * 1024;

/// Values shorter than this are not tracked: they match too much ordinary text.
const MIN_TRACKED: usize = 6;

/// Values at least this long are also searched in their base64, hex, percent and JSON forms.
const MIN_ENCODED: usize = 12;

/// Values shorter than this only count as whole words.
const MIN_ANYWHERE: usize = 12;

/// A part of a value this long stands for the value.
const MIN_PART: usize = 16;

struct Tracked {
    name: String,
    file: PathBuf,
    value: Zeroizing<String>,
}

impl Tracked {
    fn env_use(&self) -> EnvUse {
        EnvUse {
            name: self.name.clone(),
            file: self.file.clone(),
        }
    }
}

/// Secret values of env files, with a matcher for them and their encodings.
#[derive(Default)]
pub struct KnownValues {
    tracked: Vec<Tracked>,
    matcher: Option<AhoCorasick>,
    /// The tracked value each pattern of the matcher stands for.
    owners: Vec<usize>,
}

impl KnownValues {
    /// Reads `env_files`. A value that a template holds too is a documented default.
    pub fn load(env_files: &[PathBuf], templates: &[PathBuf]) -> Self {
        let mut documented = HashSet::new();
        for text in templates.iter().filter_map(|file| read(file)) {
            for entry in parse(&text).entries {
                documented.extend(entry.readings().map(str::to_owned));
            }
        }
        let mut tracked = Vec::new();
        for file in env_files {
            let Some(text) = read(file) else {
                continue;
            };
            let name = file.file_name().map(|name| name.to_string_lossy());
            let testing = name.is_some_and(|name| environment_of(&name) == "test");
            for entry in parse(&text).entries {
                for reading in entry.readings() {
                    for value in secrets(&entry.key, reading, testing) {
                        if documented.contains(value) {
                            continue;
                        }
                        tracked.push(Tracked {
                            name: entry.key.clone(),
                            file: file.clone(),
                            value: Zeroizing::new(value.to_owned()),
                        });
                    }
                }
            }
        }
        Self::build(tracked)
    }

    fn build(tracked: Vec<Tracked>) -> Self {
        let mut patterns = Zeroizing::new(Vec::new());
        let mut owners = Vec::new();
        for (index, entry) in tracked.iter().enumerate() {
            let value = entry.value.as_str();
            let forms = if value.len() >= MIN_ENCODED {
                encoded_forms(value)
            } else {
                vec![value.to_owned()]
            };
            owners.extend(std::iter::repeat_n(index, forms.len()));
            patterns.extend(forms);
        }
        let mut builder = AhoCorasick::builder();
        builder.match_kind(MatchKind::LeftmostLongest);
        let matcher = (!patterns.is_empty())
            .then(|| builder.build(patterns.iter()))
            .and_then(Result::ok);
        Self {
            tracked,
            matcher,
            owners,
        }
    }

    /// Whether `bytes` hold a copy of a value.
    pub fn is_match(&self, bytes: &[u8]) -> bool {
        let matcher = self.matcher.as_ref();
        matcher.is_some_and(|matcher| matcher.is_match(bytes))
    }

    /// The env variables whose value is `value`, or holds it when it is long enough.
    pub fn uses_of(&self, value: &str) -> Vec<EnvUse> {
        let same = |entry: &&Tracked| {
            entry.value.as_str() == value
                || (value.len() >= MIN_PART && entry.value.contains(value))
        };
        let mut uses: Vec<EnvUse> = self
            .tracked
            .iter()
            .filter(same)
            .map(Tracked::env_use)
            .collect();
        uses.dedup();
        uses
    }

    /// Copies in `text`: where each one starts and which value it is.
    fn copies<'a>(&'a self, text: &'a str) -> impl Iterator<Item = (usize, &'a Tracked)> {
        let bytes = text.as_bytes();
        let matcher = self.matcher.iter();
        let found = matcher.flat_map(move |matcher| matcher.find_iter(bytes));
        found.filter_map(move |found| {
            // A short value inside a longer word is a coincidence.
            let glued = found.len() < MIN_ANYWHERE
                && (bytes[..found.start()]
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    || bytes
                        .get(found.end())
                        .is_some_and(u8::is_ascii_alphanumeric));
            let owner = *self.owners.get(found.pattern().as_usize())?;
            let entry = self.tracked.get(owner)?;
            (!glued).then_some((found.start(), entry))
        })
    }
}

fn read(file: &Path) -> Option<Zeroizing<String>> {
    let small = fs::metadata(file).is_ok_and(|meta| meta.len() <= MAX_ENV_BYTES);
    let bytes = Zeroizing::new(small.then(|| fs::read(file).ok()).flatten()?);
    Some(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The strings to search for because of one variable: none when its value is a setting, a
/// default or public.
fn secrets<'a>(name: &str, value: &'a str, test_file: bool) -> Vec<&'a str> {
    let value = value.trim();
    // Values that were encrypted to be committed are no secrets.
    let encrypted = value.starts_with("enc:v1:") || value.starts_with("encrypted:");
    if encrypted
        || value.len() < MIN_TRACKED
        || detect::is_placeholder(value)
        || detect::is_harmless(value)
        || rules().is_weak_value(value)
    {
        return Vec::new();
    }
    if let Some(login) = detect::url_login(value) {
        // A database URL: the whole line and the password alone.
        let weak = detect::is_weak_password(login.user, login.password);
        return if weak {
            Vec::new()
        } else {
            vec![value, login.password]
        };
    }
    let upper = detect::normalize_name(name);
    let matched = rules().find_named(&upper, value);
    if matched
        .iter()
        .any(|hit| hit.rule.is_secret() && !hit.rule.generic)
    {
        return vec![value];
    }
    let public_key = !matched.is_empty() && matched.iter().all(|hit| !hit.rule.is_secret());
    if public_key
        || value.contains("://")
        || detect::is_public_name(&upper)
        || detect::describes_secret(&upper)
    {
        return Vec::new();
    }
    // Test files hold made up passwords on purpose, so only random values count there.
    let named = !test_file
        && (detect::is_secret_variable(&upper)
            || upper.split('_').any(|word| matches!(word, "KEY" | "SALT")))
        && detect::is_distinctive(value);
    if named || detect::looks_random(value) {
        vec![value]
    } else {
        Vec::new()
    }
}

/// Finds secrets with everything envsift knows: the values of env files, the provider rules and
/// secret-looking names.
pub struct Searcher {
    /// The values of the env files.
    pub known: KnownValues,
    /// Literal parts of provider keys, where case matters.
    rule_words: Option<AhoCorasick>,
    /// Words of secret-looking names, in any case.
    name_words: Option<AhoCorasick>,
}

impl Searcher {
    /// A searcher for these env values.
    pub fn new(known: KnownValues) -> Self {
        let keywords = rules().rules.iter().flat_map(|rule| &rule.keywords);
        let keywords = keywords.map(String::as_str).chain(["key-"]);
        let names = [
            "bearer",
            "credential",
            "key",
            "pass",
            "pwd",
            "secret",
            "token",
        ];
        let mut any_case = AhoCorasick::builder();
        any_case.ascii_case_insensitive(true);
        Self {
            known,
            rule_words: AhoCorasick::new(keywords).ok(),
            name_words: any_case.build(names).ok(),
        }
    }

    /// Whether `bytes` can hold a secret. Cheap, to skip most of a large file.
    pub fn might_hold(&self, bytes: &[u8]) -> bool {
        let words = [&self.rule_words, &self.name_words];
        let worded = words
            .into_iter()
            .flatten()
            .any(|words| words.is_match(bytes));
        worded || self.known.is_match(bytes)
    }

    /// Secrets in `text`: what the rules and names find line by line, and every copy of an env
    /// value.
    pub fn find(&self, text: &str, names: Names) -> Vec<Found> {
        let lines: Vec<&str> = text.lines().collect();
        let mut found = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if !line.contains(ALLOW_MARKER) && self.might_hold(line.as_bytes()) {
                detect::scan_line(line, index + 1, names, &mut found);
            }
        }
        detect::fill_pem_blocks(&lines, &mut found);
        self.add_copies(text, &lines, &mut found);
        found
    }

    fn add_copies(&self, text: &str, lines: &[&str], found: &mut Vec<Found>) {
        let mut line = 1;
        let mut counted = 0;
        for (start, entry) in self.known.copies(text) {
            line += text[counted..start].matches('\n').count();
            counted = start;
            if lines
                .get(line - 1)
                .is_some_and(|text| text.contains(ALLOW_MARKER))
            {
                continue;
            }
            let value = entry.value.as_str();
            let same = found.iter_mut().find(|item| {
                item.line == line && (item.value.contains(value) || value.contains(&item.value))
            });
            if let Some(item) = same {
                item.env = Some(entry.env_use());
                continue;
            }
            let detection = detect::classify_entry(&entry.name, value)
                .unwrap_or_else(|| Detection::credential(format!("Value of {}", entry.name)));
            found.push(Found {
                detection,
                value: value.to_owned(),
                variable: None,
                line,
                env: Some(entry.env_use()),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made up, and nothing a provider rule knows.
    fn password() -> String {
        ["Vd8!pLq2", "+xWm5rTz"].concat()
    }

    fn session() -> String {
        ["q7Rk2mXw", "9PzL4vNs", "T6hYb3Jd"].concat()
    }

    fn load(env: &str, template: &str) -> KnownValues {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        let example = dir.path().join(".env.example");
        fs::write(&file, env).unwrap();
        fs::write(&example, template).unwrap();
        KnownValues::load(&[file], &[example])
    }

    fn tracked(known: &KnownValues) -> Vec<&str> {
        let mut names: Vec<&str> = known.tracked.iter().map(|t| t.name.as_str()).collect();
        names.dedup();
        names
    }

    #[test]
    fn tracks_secrets_and_leaves_settings_alone() {
        let env = format!(
            "PORT=3000\nNODE_ENV=development\nFLAG=true\nAPP_NAME=Acme Store\n\
             AUTH_PROVIDER=google\nAPI_URL=https://api.acme.io/v1\n\
             NEXT_PUBLIC_POSTHOG_KEY=abcDEF123456789\nGOOGLE_CLIENT_ID=1234567890abcdef1234\n\
             LOCAL_DATABASE_URL=postgres://postgres:postgres@localhost:5432/app\n\
             DB_PASSWORD={password}\nSESSION={session}\n\
             DATABASE_URL=postgres://app:{password2}@db.acme.io/app\n\
             DEFAULT_TOKEN=documented-Value-123\n",
            password = password(),
            session = session(),
            password2 = "s3cr3tPassw0rd",
        );
        let known = load(&env, "DEFAULT_TOKEN=documented-Value-123\n");
        assert_eq!(tracked(&known), ["DB_PASSWORD", "SESSION", "DATABASE_URL"]);
    }

    #[test]
    fn finds_copies_in_any_form() {
        let env = format!("DB_PASSWORD={}\nSESSION={}\n", password(), session());
        let searcher = Searcher::new(load(&env, ""));
        let encoded = envsift_crypto::encoding::b64_encode_no_pad(session().as_bytes());
        let code = format!(
            "const a = connect(\"{}\");\n// nothing\ndata:\n  session: {encoded}\n",
            password()
        );
        let found = searcher.find(&code, Names::Source);
        let lines: Vec<usize> = found.iter().map(|item| item.line).collect();
        assert_eq!(lines, [1, 4]);
        let names: Vec<&str> = found
            .iter()
            .filter_map(|item| item.env.as_ref().map(|env| env.name.as_str()))
            .collect();
        assert_eq!(names, ["DB_PASSWORD", "SESSION"]);
        assert_eq!(found[1].value, session());
        let allowed = format!("x = \"{}\" // envsift:allow\n", password());
        assert_eq!(searcher.find(&allowed, Names::Source).len(), 0);
    }

    #[test]
    fn short_values_only_count_as_words() {
        let searcher = Searcher::new(load("SMTP_PASS=Ab12Cd34\n", ""));
        assert_eq!(searcher.find("pw: Ab12Cd34;", Names::Source).len(), 1);
        assert_eq!(searcher.find("hashAb12Cd34ef", Names::Source).len(), 0);
    }

    #[test]
    fn says_where_a_value_is_used() {
        let url = format!("postgres://app:{}@db.acme.io/app", session());
        let known = load(&format!("DATABASE_URL={url}\n"), "");
        let uses = known.uses_of(&session());
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].name, "DATABASE_URL");
        assert_eq!(known.uses_of("something else entirely").len(), 0);
        let prefix = url.strip_suffix("/app").unwrap();
        assert_eq!(known.uses_of(prefix).len(), 1);
    }
}
