//! What the libraries that load env files make of them.
//!
//! The parser reads a file like dotenv. Other loaders end a value at another `#`, know other
//! escapes, and most fill in `$NAME`, each with its own rules. [`values`] gives the values that a
//! program gets from its [`Loader`]. The cases in `fixtures/loaders` come from the real libraries,
//! and a system test runs them again.
//!
//! Some loaders also run the command in `$(...)`. Nothing here does: it stays as text.

use std::collections::{BTreeMap, BTreeSet, HashMap, btree_map};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::compose::matching_brace;
use crate::parser::{Document, Entry};

/// Values stop growing here, so values that repeat each other cannot fill the memory.
const MAX_LENGTH: usize = 256 * 1024;

/// References inside references deeper than this stay as text, so a file cannot use up the stack.
const MAX_DEPTH: usize = 64;

/// A value that still has references after this many replacements refers to itself.
const MAX_STEPS: usize = 200;

/// Names and values. A name is there once.
pub type Values = BTreeMap<String, Zeroizing<String>>;

/// What a program gets when its loader loads env files.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// The values.
    pub values: Values,
    /// Values of lines that another line for the same name took the place of. One that came
    /// between the two can have them inside.
    pub replaced: Vec<(String, Zeroizing<String>)>,
    /// By name: the variables that a reference in the value was filled in from.
    sources: BTreeMap<String, BTreeSet<String>>,
}

impl Loaded {
    /// The variables whose values went into the one of `name`, also through others. Their text
    /// can have changed on the way: some loaders take a `$` in it for another reference.
    pub fn sources_of(&self, name: &str) -> BTreeSet<&str> {
        let mut found = BTreeSet::new();
        let mut open = vec![name];
        while let Some(name) = open.pop() {
            for source in self.sources.get(name).into_iter().flatten() {
                if found.insert(source.as_str()) {
                    open.push(source);
                }
            }
        }
        found
    }

    /// Adds what a weaker file gives.
    pub(crate) fn add(&mut self, other: Self) {
        self.replaced.extend(other.replaced);
        for (name, value) in other.values {
            match self.values.entry(name) {
                btree_map::Entry::Vacant(place) => {
                    place.insert(value);
                }
                btree_map::Entry::Occupied(known) => {
                    self.replaced.push((known.key().clone(), value));
                }
            }
        }
        for (name, sources) in other.sources {
            self.sources.entry(name).or_default().extend(sources);
        }
    }
}

/// Returns the value of a variable of the process, such as one that the shell sets.
pub type Shell<'a> = &'a dyn Fn(&str) -> Option<String>;

/// A library that loads env files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Loader {
    /// dotenv 16 and 17, Node's `--env-file` and what is built on them without expansion.
    Dotenv,
    /// dotenv with dotenv-expand 12 or 13.
    DotenvExpand,
    /// `@next/env`, with dotenv-expand 10. Create React App, Vue CLI and Parcel have version 5,
    /// which does the same but does not know `${NAME:-default}`.
    Next,
    /// `@expo/env`.
    Expo,
    /// Vite and what is built on it.
    Vite,
    /// `c12`, the loader of Nuxt.
    Nuxt,
    /// Bun itself.
    Bun,
    /// Wrangler, for `.env` files. It reads `.dev.vars` like dotenv.
    Wrangler,
    /// python-dotenv: Flask, FastAPI and most of Python.
    PythonDotenv,
    /// Docker Compose.
    Compose,
    /// The dotenv gem.
    RubyDotenv,
    /// `github.com/joho/godotenv`.
    Godotenv,
    /// `vlucas/phpdotenv`, the loader of Laravel.
    Phpdotenv,
    /// `symfony/dotenv`.
    Symfony,
}

/// A variable that a value refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// Its name.
    pub name: String,
    /// Whether nothing is left of the reference when the variable is not set.
    pub drops: bool,
}

/// The values that a program gets when `loader` loads `files`. See [`load`].
pub fn values(loader: Loader, files: &[&Document], shell: Shell<'_>) -> Values {
    load(loader, files, shell).values
}

/// What a program gets when `loader` loads `files`, highest precedence first.
///
/// `shell` answers for the process that loads them. References look there in the order of the
/// loader, but a variable of the files is in the result even when the shell sets it too.
pub fn load(loader: Loader, files: &[&Document], shell: Shell<'_>) -> Loaded {
    if loader == Loader::Compose {
        let lines = files.iter().rev().flat_map(|file| &file.entries);
        return expand(loader, lines.collect(), shell);
    }
    if loader.merges_files() {
        return expand(loader, winners(files), shell);
    }
    let mut found = Loaded::default();
    for file in files {
        // What an earlier file set is in the process now, so this one finds it there.
        let process = |name: &str| {
            let set = || {
                found
                    .values
                    .get(name)
                    .map(|value| value.as_str().to_owned())
            };
            shell(name).or_else(set)
        };
        let lines = if loader.reads_objects() {
            winners(&[*file])
        } else {
            file.entries.iter().collect()
        };
        let own = expand(loader, lines, &process);
        found.add(own);
    }
    found
}

/// The assignments that win, each in the place where its name comes first: what is left when a
/// loader puts them into an object.
fn winners<'a>(files: &[&'a Document]) -> Vec<&'a Entry> {
    let mut places: HashMap<&str, usize> = HashMap::new();
    let mut lines: Vec<&Entry> = Vec::new();
    for entry in files.iter().rev().flat_map(|file| &file.entries) {
        let place = *places.entry(entry.key.as_str()).or_insert(lines.len());
        if place == lines.len() {
            lines.push(entry);
        } else {
            lines[place] = entry;
        }
    }
    lines
}

fn expand(loader: Loader, lines: Vec<&Entry>, process: Shell<'_>) -> Loaded {
    let mut expander = Expander::new(loader, process);
    if loader.looks_ahead() {
        let ahead = lines.iter().map(|entry| (entry.key.as_str(), *entry));
        expander.ahead = ahead.collect();
    }
    let mut found = Loaded::default();
    for entry in lines {
        let value = expander.entry(entry);
        let replaced = found.values.insert(entry.key.clone(), value);
        let replaced = replaced.map(|value| (entry.key.clone(), value));
        found.replaced.extend(replaced);
    }
    found.sources = expander.sources;
    found
}

impl Loader {
    /// Whether an unquoted value ends at every `#`. For the others a comment needs a space in
    /// front of it.
    pub fn stops_at_every_hash(self) -> bool {
        self.is_javascript() || matches!(self, Self::RubyDotenv | Self::Phpdotenv)
    }

    /// The value of `entry` before anything is filled in.
    pub fn read(self, entry: &Entry) -> &str {
        self.split(entry).0
    }

    /// Name and value of every variable before anything is filled in, in the order of the file.
    pub fn pairs(self, file: &Document) -> Vec<(String, Zeroizing<String>)> {
        let entries = file.unique_entries().into_iter();
        let pair = |entry: &Entry| {
            let value = Zeroizing::new(self.read(entry).to_owned());
            (entry.key.clone(), value)
        };
        entries.map(pair).collect()
    }

    /// The variables that this loader puts into the value of `entry`.
    pub fn references(self, entry: &Entry) -> Vec<Reference> {
        let nothing = |_: &str| None;
        let mut expander = Expander::new(self, &nothing);
        expander.references = Some(Vec::new());
        expander.entry(entry);
        expander.references.unwrap_or_default()
    }

    /// These read a value like the parser does.
    fn is_javascript(self) -> bool {
        matches!(
            self,
            Self::Dotenv
                | Self::DotenvExpand
                | Self::Next
                | Self::Expo
                | Self::Vite
                | Self::Nuxt
                | Self::Bun
                | Self::Wrangler
        )
    }

    /// Whether it puts all files together before it fills in references. The others finish one
    /// file after the other.
    fn merges_files(self) -> bool {
        matches!(
            self,
            Self::DotenvExpand | Self::Expo | Self::Vite | Self::Wrangler | Self::Symfony
        )
    }

    /// Whether only the last line of a name exists for it.
    fn reads_objects(self) -> bool {
        self.is_javascript() || self == Self::Symfony
    }

    /// Whether a reference finds a variable that a later line sets.
    fn looks_ahead(self) -> bool {
        matches!(
            self,
            Self::Next | Self::Expo | Self::Vite | Self::Nuxt | Self::Bun | Self::Symfony
        )
    }

    /// Whether references find only variables of the files.
    fn ignores_process(self) -> bool {
        matches!(self, Self::Wrangler | Self::Godotenv)
    }

    /// Whether `${NAME` ends without its brace, so the rest of an unknown `${NAME:x}` stays.
    fn needs_no_brace(self) -> bool {
        matches!(self, Self::Expo | Self::RubyDotenv | Self::Godotenv)
    }

    /// Whether a reference stays as it is when the variable is not set.
    fn keeps_unset(self) -> bool {
        matches!(self, Self::Nuxt | Self::Phpdotenv)
    }

    /// What can follow the name in `${...}`, the longer ones first.
    fn operators(self) -> &'static [&'static str] {
        match self {
            Self::Compose => &[":+", ":-", ":?", "+", "-", "?"],
            Self::Expo | Self::Nuxt => &[":-", "-"],
            Self::Symfony => &[":-", ":="],
            Self::Bun => &[":-"],
            _ => &[],
        }
    }

    /// Whether a name can have `c` in it.
    fn has_in_name(self, c: char) -> bool {
        match self {
            Self::Godotenv => is_word(c) && !c.is_ascii_lowercase(),
            Self::Expo => is_word(c) || c == '.',
            _ => is_word(c),
        }
    }

    /// The length of the name behind a `$` without braces.
    fn bare_name(self, text: &str) -> usize {
        let takes_digit = matches!(
            self,
            Self::Expo | Self::Nuxt | Self::Bun | Self::RubyDotenv | Self::Godotenv
        );
        let is_digit = text.starts_with(|c: char| c.is_ascii_digit());
        if matches!(self, Self::PythonDotenv | Self::Phpdotenv) || is_digit && !takes_digit {
            return 0;
        }
        text.find(|c: char| !self.has_in_name(c))
            .unwrap_or(text.len())
    }

    /// The length of the name behind a `${`.
    fn braced_name(self, text: &str) -> usize {
        let has_dots = self == Self::Phpdotenv;
        let ends = |c: char| !(self.has_in_name(c) || c == '.' && has_dots);
        text.find(ends).unwrap_or(text.len())
    }

    /// The text of the value without its quotes and the comment behind it, and the quote.
    fn split(self, entry: &Entry) -> (&str, Option<char>) {
        if self.is_javascript() {
            return (entry.value.as_str(), entry.quote);
        }
        let written = entry.written.as_str();
        let value = written.trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
        if let Some(quote) = quote {
            return match closing_quote(value, quote) {
                Some(end) => (&value[1..end], Some(quote)),
                // Most of them refuse the file.
                None => (entry.value.as_str(), Some('\'')),
            };
        }
        // Without a value, these two see a comment in `KEY= # note`.
        let counts_space = matches!(self, Self::PythonDotenv | Self::Symfony);
        let text = if counts_space { written } else { value };
        let is_comment = |at: &usize| {
            self.stops_at_every_hash()
                || text[..*at].ends_with(char::is_whitespace)
                || *at == 0 && self == Self::Symfony
        };
        let hashes = text.match_indices('#').map(|(at, _)| at);
        let mut comments = hashes.filter(is_comment);
        let end = if self == Self::Godotenv {
            comments.next_back()
        } else {
            comments.next()
        };
        (text[..end.unwrap_or(text.len())].trim(), None)
    }

    /// What a backslash and the character behind it become. `None` when the backslash stays.
    fn unescape(self, quote: Option<char>, escaped: char) -> Option<char> {
        let (codes, plain) = match (self, quote) {
            _ if self.is_javascript() => ("", "$"),
            (Self::PythonDotenv, Some('"')) => ("abfnrtv", "\\\"'"),
            (Self::PythonDotenv, Some(_)) => ("", "\\'"),
            (Self::Compose, Some('"')) => ("abfnrtv", "\\\"$"),
            (Self::Compose, Some(_)) => ("", "'"),
            (Self::Phpdotenv, Some('"')) => ("fnrtv", "\\\"$"),
            (Self::Symfony, Some('"')) => ("nr", "\\\"$"),
            (Self::Symfony, None) => ("", "\\\"$"),
            (Self::Godotenv | Self::RubyDotenv, None | Some('"')) => ("", "$"),
            _ => ("", ""),
        };
        if codes.contains(escaped) {
            return Some(match escaped {
                'a' => '\x07',
                'b' => '\x08',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                _ => '\x0b',
            });
        }
        plain.contains(escaped).then_some(escaped)
    }

    /// These two take out all escapes but `\$` before they look for references.
    fn without_escapes(self, text: &str, quote: Option<char>) -> Zeroizing<String> {
        let is_double = quote == Some('"');
        let applies = match self {
            Self::RubyDotenv => quote != Some('\''),
            Self::Godotenv => is_double,
            _ => false,
        };
        let mut result = Zeroizing::new(String::with_capacity(text.len()));
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            let escaped = if applies && c == '\\' {
                chars.next()
            } else {
                None
            };
            match escaped {
                None => result.push(c),
                Some('n') if self == Self::Godotenv => result.push('\n'),
                Some('r') if self == Self::Godotenv => result.push('\r'),
                Some(kept) if kept == '$' || is_double && matches!(kept, 'n' | 'r') => {
                    result.extend([c, kept]);
                }
                Some(other) => result.push(other),
            }
        }
        result
    }

    /// Whether every `$` in the text stays.
    fn is_literal(self, quote: Option<char>) -> bool {
        quote == Some('\'') && !self.is_javascript() && self != Self::PythonDotenv
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Where the quote at the start of `value` closes. Only a comment may follow it.
fn closing_quote(value: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    let (end, _) = value.char_indices().skip(1).find(|(_, c)| {
        let is_end = *c == quote && !escaped;
        escaped = *c == '\\' && !escaped;
        is_end
    })?;
    let rest = value[end + 1..].trim_start();
    (rest.is_empty() || rest.starts_with('#')).then_some(end)
}

/// Every `$` without a backslash in front of it.
fn dollars(text: &str) -> impl DoubleEndedIterator<Item = usize> {
    let all = text.match_indices('$').map(|(at, _)| at);
    all.filter(move |at| !text[..*at].ends_with('\\'))
}

/// The last `$NAME`, `${NAME}` or `${NAME:-default}`: what is written, the name and the default.
fn last_reference(text: &str) -> Option<(&str, &str, &str)> {
    let text = &text[dollars(text).next_back()?..];
    let name = &text[1..];
    let name = name.strip_prefix('{').unwrap_or(name);
    let (name, rest) = name.split_at(name.find(|c: char| !is_word(c)).unwrap_or(name.len()));
    let default = rest.strip_prefix(":-").unwrap_or_default();
    let default = &default[..default.find(['}', '\\']).unwrap_or(default.len())];
    let rest = rest.strip_prefix(":-").unwrap_or(rest);
    let rest = &rest[default.len()..];
    let rest = rest.strip_prefix('}').unwrap_or(rest);
    let written = &text[..text.len() - rest.len()];
    (!name.is_empty()).then_some((written, name, default))
}

/// The first `$NAME` or `${...}` without braces inside: what is written, and the inside.
fn first_reference(text: &str) -> Option<(&str, &str)> {
    dollars(text).find_map(|at| {
        let text = &text[at..];
        if let Some(body) = text[1..].strip_prefix('{') {
            let end = body.find(['{', '}']).filter(|end| *end > 0)?;
            return body[end..]
                .starts_with('}')
                .then(|| (&text[..end + 3], &body[..end]));
        }
        let name = &text[1..];
        let name = &name[..name.find(|c: char| !is_word(c)).unwrap_or(name.len())];
        let is_name = !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit());
        is_name.then(|| (&text[..=name.len()], name))
    })
}

/// `text.replace(old, new)` in JavaScript: the first place, and `$$` in the new text is one `$`.
fn replace_first(text: &str, old: &str, new: &str) -> Zeroizing<String> {
    let new = Zeroizing::new(new.replace("$$", "$"));
    Zeroizing::new(text.replacen(old, &new, 1))
}

struct Expander<'a> {
    loader: Loader,
    process: Shell<'a>,
    /// Lines that a reference finds before their turn.
    ahead: HashMap<&'a str, &'a Entry>,
    /// Finished values, and `None` for the ones being worked on.
    done: HashMap<&'a str, Option<Zeroizing<String>>>,
    depth: usize,
    /// The names of the values being worked on.
    working: Vec<&'a str>,
    /// See [`Loaded::sources_of`].
    sources: BTreeMap<String, BTreeSet<String>>,
    /// What the values refer to, when somebody wants to know.
    references: Option<Vec<Reference>>,
}

impl<'a> Expander<'a> {
    fn new(loader: Loader, process: Shell<'a>) -> Self {
        Self {
            loader,
            process,
            ahead: HashMap::new(),
            done: HashMap::new(),
            depth: 0,
            working: Vec::new(),
            sources: BTreeMap::new(),
            references: None,
        }
    }

    fn entry(&mut self, entry: &'a Entry) -> Zeroizing<String> {
        let key = entry.key.as_str();
        if self.ahead.contains_key(key) {
            if let Some(Some(value)) = self.done.get(key) {
                return value.clone();
            }
            self.done.insert(key, None);
        }
        self.working.push(key);
        let (text, quote) = self.loader.split(entry);
        let value = match self.loader {
            Loader::Dotenv => Zeroizing::new(text.to_owned()),
            Loader::Next => self.by_last_reference(text),
            Loader::DotenvExpand | Loader::Vite | Loader::Wrangler => self.by_first_reference(text),
            loader => self.text(&loader.without_escapes(text, quote), quote),
        };
        self.working.pop();
        self.done.insert(key, Some(value.clone()));
        value
    }

    /// A variable of the process.
    fn in_process(&self, name: &str) -> Option<Zeroizing<String>> {
        if self.loader.ignores_process() {
            return None;
        }
        let value = (self.process)(name).map(Zeroizing::new);
        value.filter(|value| self.loader != Loader::Expo || !value.is_empty())
    }

    /// A variable of the files, as it is now: finished, or as its line has it.
    fn in_files(&self, name: &str) -> Option<Zeroizing<String>> {
        let done = self.done.get(name).cloned().flatten();
        done.or_else(|| self.ahead.get(name).map(|entry| entry.value.clone()))
    }

    fn variable(&mut self, name: &str) -> Option<Zeroizing<String>> {
        if let Some(value) = self.in_process(name) {
            return Some(value);
        }
        if let Some(done) = self.done.get(name) {
            // Nothing when the value refers to itself.
            return Some(done.clone().unwrap_or_default());
        }
        let entry = *self.ahead.get(name)?;
        Some(self.entry(entry))
    }

    /// dotenv-expand 10 puts the value of the last reference into the text, and starts again.
    fn by_last_reference(&mut self, text: &str) -> Zeroizing<String> {
        let mut result = Zeroizing::new(text.to_owned());
        let mut steps = 0;
        while let Some((written, name, default)) = last_reference(&result) {
            steps += 1;
            if steps > MAX_STEPS || result.len() > MAX_LENGTH {
                return Zeroizing::new(text.to_owned());
            }
            self.refers_to(name, default.is_empty());
            let set = self.in_process(name);
            // The default comes before a value from the files.
            let is_default =
                !default.is_empty() && set.as_ref().is_none_or(|value| value.is_empty());
            let value = if is_default {
                Zeroizing::new(default.to_owned())
            } else {
                let set = set.or_else(|| self.in_files(name));
                set.unwrap_or_default()
            };
            if !is_default {
                self.fills_in(name, &value);
            }
            result = replace_first(&result, written, &value);
        }
        Zeroizing::new(result.replace("\\$", "$"))
    }

    /// dotenv-expand 12 puts the value of the first reference into the text, and starts again.
    fn by_first_reference(&mut self, text: &str) -> Zeroizing<String> {
        let mut result = Zeroizing::new(text.to_owned());
        let mut seen: Vec<Zeroizing<String>> = Vec::new();
        while let Some((written, inside)) = first_reference(&result) {
            if seen.len() == MAX_STEPS || result.len() > MAX_LENGTH {
                return Zeroizing::new(text.to_owned());
            }
            let sign = inside.find(['+', '-']);
            let (name, other) = sign.map_or((inside, ""), |at| (&inside[..at], &inside[at + 1..]));
            let name = sign.and_then(|_| name.strip_suffix(':')).unwrap_or(name);
            self.refers_to(name, sign.is_none());
            let own = self.in_files(name);
            let value = self.in_process(name).or_else(|| own.clone());
            let value = value.filter(|value| !value.is_empty());
            let is_loop = |value: &Zeroizing<String>| *value == result || seen.contains(value);
            let is_alternative = sign.is_some_and(|at| inside[at..].starts_with('+'));
            if let Some(value) = value.as_ref().filter(|_| !is_alternative) {
                self.fills_in(name, value);
            }
            let new = match &value {
                Some(_) if is_alternative => other,
                None if is_alternative => "",
                Some(value) if !is_loop(value) => value.as_str(),
                _ => other,
            };
            let next = replace_first(&result, written, new);
            // A value that is only a reference is not read again.
            let is_final = own.is_some() && value.as_ref() == Some(&next);
            seen.push(std::mem::replace(&mut result, next));
            if is_final {
                break;
            }
        }
        Zeroizing::new(result.replace("\\$", "$"))
    }

    fn text(&mut self, text: &str, quote: Option<char>) -> Zeroizing<String> {
        if self.depth == MAX_DEPTH {
            return Zeroizing::new(text.to_owned());
        }
        self.depth += 1;
        let is_literal = self.loader.is_literal(quote);
        let mut result = Zeroizing::new(String::with_capacity(text.len()));
        let mut rest = text;
        while let Some(at) = rest.find(['$', '\\']) {
            if result.len() > MAX_LENGTH {
                break;
            }
            result.push_str(&rest[..at]);
            rest = &rest[at..];
            // `$` and `\` are one byte each.
            let (sign, after) = rest.split_at(1);
            let mut chars = after.chars();
            let escaped = chars.next().filter(|_| sign == "\\");
            if let Some(c) = escaped.and_then(|c| self.loader.unescape(quote, c)) {
                result.push(c);
                rest = chars.as_str();
                continue;
            }
            let is_reference = sign == "$" && !is_literal;
            let reference = is_reference.then(|| self.reference(after)).flatten();
            if let Some((value, tail)) = reference {
                result.push_str(&value);
                rest = tail;
            } else {
                result.push_str(sign);
                rest = after;
            }
        }
        result.push_str(rest);
        self.depth -= 1;
        result
    }

    /// The value of the reference behind a `$`, and what follows it. `None` when it is not one.
    fn reference<'t>(&mut self, text: &'t str) -> Option<(Zeroizing<String>, &'t str)> {
        if let Some(tail) = text.strip_prefix('$') {
            let is_escape = self.loader == Loader::Compose;
            return is_escape.then(|| (Zeroizing::new("$".to_owned()), tail));
        }
        if let Some(body) = text.strip_prefix('{') {
            return if self.loader == Loader::PythonDotenv {
                self.python(body)
            } else {
                self.braces(body)
            };
        }
        let (name, tail) = text.split_at(self.loader.bare_name(text));
        let value = self.word(name)?;
        let brace = tail.strip_prefix('}');
        let brace = brace.filter(|_| self.loader.needs_no_brace());
        Some((value, brace.unwrap_or(tail)))
    }

    /// A reference without an operator.
    fn word(&mut self, name: &str) -> Option<Zeroizing<String>> {
        if name.is_empty() {
            return None;
        }
        let keeps = self.loader.keeps_unset();
        self.refers_to(name, !keeps);
        let value = self.variable(name);
        self.fills_in(name, value.as_ref().map_or("", |value| value.as_str()));
        if keeps {
            value
        } else {
            Some(value.unwrap_or_default())
        }
    }

    /// The inside of `${...}`, and what follows it.
    fn braces<'t>(&mut self, body: &'t str) -> Option<(Zeroizing<String>, &'t str)> {
        let (name, rest) = body.split_at(self.loader.braced_name(body));
        let mut operators = self.loader.operators().iter();
        let operator = operators.find(|operator| rest.starts_with(**operator));
        if let Some(operator) = operator.filter(|_| !name.is_empty()) {
            let end = matching_brace(rest);
            // Expo does not know an empty default.
            let end = end.filter(|end| self.loader != Loader::Expo || *end > operator.len());
            if let Some(end) = end {
                let value = self.operation(name, operator, &rest[operator.len()..end]);
                return Some((value, &rest[end + 1..]));
            }
        }
        let tail = rest.strip_prefix('}');
        let tail = tail.or_else(|| self.loader.needs_no_brace().then_some(rest))?;
        Some((self.word(name)?, tail))
    }

    /// python-dotenv takes everything up to the first brace, and the default as it is.
    fn python<'t>(&mut self, body: &'t str) -> Option<(Zeroizing<String>, &'t str)> {
        let (inside, tail) = body.split_once('}')?;
        let Some((name, default)) = inside.split_once(':') else {
            let value = self.word(inside);
            return Some((value.unwrap_or_default(), tail));
        };
        let default = default.strip_prefix('-')?;
        self.refers_to(name, false);
        let value = self.variable(name);
        self.fills_in(name, value.as_ref().map_or("", |value| value.as_str()));
        let value = value.unwrap_or_else(|| Zeroizing::new(default.to_owned()));
        Some((value, tail))
    }

    fn operation(&mut self, name: &str, operator: &str, other: &str) -> Zeroizing<String> {
        self.refers_to(name, false);
        let empty_counts = match self.loader {
            Loader::Bun => true,
            Loader::Nuxt | Loader::Compose => !operator.starts_with(':'),
            _ => false,
        };
        let value = self.variable(name);
        let value = value.filter(|value| empty_counts || !value.is_empty());
        if !operator.ends_with('+') {
            self.fills_in(name, value.as_ref().map_or("", |value| value.as_str()));
        }
        match operator.trim_start_matches(':') {
            "+" if value.is_some() => self.text(other, None),
            "-" | "=" => value.unwrap_or_else(|| self.text(other, None)),
            "?" => value.unwrap_or_default(),
            _ => Zeroizing::default(),
        }
    }

    /// Remembers that `value` of the variable `name` becomes a part of the current value.
    fn fills_in(&mut self, name: &str, value: &str) {
        if value.is_empty() {
            return;
        }
        for key in &self.working {
            let sources = self.sources.entry((*key).to_owned()).or_default();
            sources.insert(name.to_owned());
        }
    }

    fn refers_to(&mut self, name: &str, drops: bool) {
        if let Some(references) = &mut self.references {
            references.push(Reference {
                name: name.to_owned(),
                drops,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fmt::Write as _;

    use proptest::prelude::*;

    use super::*;
    use crate::parser::parse;

    const ALL: [Loader; 14] = [
        Loader::Dotenv,
        Loader::DotenvExpand,
        Loader::Next,
        Loader::Expo,
        Loader::Vite,
        Loader::Nuxt,
        Loader::Bun,
        Loader::Wrangler,
        Loader::PythonDotenv,
        Loader::Compose,
        Loader::RubyDotenv,
        Loader::Godotenv,
        Loader::Phpdotenv,
        Loader::Symfony,
    ];

    /// One case of `fixtures/loaders/cases.json`.
    #[derive(Debug, Deserialize)]
    struct Case {
        /// `.env.local` wins over `.env`.
        files: BTreeMap<String, String>,
        #[serde(default)]
        shell: BTreeMap<String, String>,
        /// By variable: the loaders that read each value.
        values: BTreeMap<String, BTreeMap<String, Vec<Loader>>>,
        /// Loaders that read something else than we do.
        #[serde(default)]
        differs: BTreeSet<Loader>,
    }

    fn read(loader: Loader, texts: &[&str], shell: &BTreeMap<String, String>) -> Values {
        let documents: Vec<Document> = texts.iter().map(|text| parse(text)).collect();
        let files: Vec<&Document> = documents.iter().collect();
        values(loader, &files, &|name| shell.get(name).cloned())
    }

    fn value(loader: Loader, text: &str) -> String {
        let values = read(loader, &[text], &BTreeMap::new());
        values["V"].as_str().to_owned()
    }

    #[test]
    fn reads_what_the_real_loaders_read() {
        let text = include_str!("../../../fixtures/loaders/cases.json");
        let cases: Vec<Case> = serde_json::from_str(text).unwrap();
        assert!(cases.len() >= 150);
        for case in cases {
            let texts: Vec<&str> = case.files.values().rev().map(String::as_str).collect();
            let mut differs = BTreeSet::new();
            for (name, readings) in &case.values {
                for (expected, loaders) in readings {
                    for loader in loaders {
                        // Laravel reads one file.
                        let is_alone = *loader == Loader::Phpdotenv;
                        let texts = if is_alone { &texts[..1] } else { &texts[..] };
                        let found = read(*loader, texts, &case.shell);
                        let is_same = found[name].as_str() == expected;
                        if !is_same {
                            differs.insert(*loader);
                        }
                        let is_known = case.differs.contains(loader);
                        assert!(
                            is_same || is_known,
                            "{loader:?}: {:?} {case:?}",
                            found[name]
                        );
                    }
                }
            }
            assert_eq!(differs, case.differs, "{case:?}");
        }
    }

    #[test]
    fn knows_what_went_into_a_value() {
        let shell = BTreeMap::from([("H".to_owned(), "from-$shell-xyz".to_owned())]);
        for loader in ALL {
            for secret in [
                "ab12-cd34-xyz",
                "'ab$cd-xyz'",
                "ab\\$cd-xyz",
                "\"ab$$cd-xyz\"",
            ] {
                for form in [
                    "${S}",
                    "<$S>",
                    "\"${S}\"",
                    "${NO:-${S}}",
                    "${NO:-$S}",
                    "${S:+yes}",
                    "$H",
                    "${NO}",
                    "plain",
                ] {
                    let text = format!("S={secret}\nV={form}\nW=${{V}}\n");
                    let document = parse(&text);
                    let look_up = |name: &str| shell.get(name).cloned();
                    let loaded = load(loader, &[&document], &look_up);
                    let source = if form == "$H" { "H" } else { "S" };
                    for name in ["V", "W"] {
                        let is_there = loaded.values[name].contains("xyz");
                        let sources = loaded.sources_of(name);
                        let case = format!("{loader:?}: {text} gives {:?}", loaded.values[name]);
                        assert_eq!(sources.contains(source), is_there, "{case}");
                    }
                    assert!(loaded.sources_of("S").is_empty());
                }
            }
        }
        let texts = ["V=${S}\n", "S=${T}\nT=1\n"].map(parse);
        let loaded = load(Loader::Next, &[&texts[1], &texts[0]], &|_| None);
        assert!(loaded.sources_of("V").into_iter().eq(["S", "T"]));
    }

    #[test]
    fn wrangler_does_not_look_into_the_shell() {
        let shell = BTreeMap::from([("H".to_owned(), "shell".to_owned())]);
        let found = read(Loader::Wrangler, &["V=${H:-none}\nW=$V"], &shell);
        assert_eq!(found["W"].as_str(), "none");
    }

    #[test]
    fn values_that_refer_to_themselves_end() {
        for loader in ALL {
            for text in [
                "V=x$V",
                "V=1$B\nB=2$V",
                "V=${V:-$V}",
                "V=$V$V",
                "V=${B}\nB=$V$V",
            ] {
                assert!(value(loader, text).len() < 1000, "{loader:?} {text}");
            }
        }
    }

    #[test]
    fn values_stop_growing() {
        let mut text = "V0=0123456789\n".to_owned();
        for index in 1..40 {
            let before = index - 1;
            let _ = writeln!(text, "V{index}=${{V{before}}}${{V{before}}}");
        }
        text.push_str("V=${V39}");
        for loader in ALL {
            assert!(value(loader, &text).len() < 8 * MAX_LENGTH, "{loader:?}");
        }
    }

    #[test]
    fn long_chains_do_not_use_up_the_stack() {
        let mut text = "V=1\n".to_owned();
        for index in 0..2_000 {
            let _ = writeln!(text, "V{index}=${{V{}}}", index + 1);
        }
        let _ = writeln!(text, "N={}1{}", "${B:-".repeat(5_000), "}".repeat(5_000));
        for loader in ALL {
            let found = read(loader, &[&text], &BTreeMap::new());
            assert_eq!(found.len(), 2_002, "{loader:?}");
        }
    }

    #[test]
    fn knows_what_a_value_refers_to() {
        let references = |loader: Loader, text: &str| {
            let document = parse(text);
            let found = loader.references(&document.entries[0]);
            let found = found.into_iter().map(|it| (it.name, it.drops));
            found.collect::<Vec<_>>()
        };
        let text = "V=$A-${B}-${C:-c}-\\$D";
        let found = |names: &[(&str, bool)]| {
            let names = names
                .iter()
                .map(|(name, drops)| ((*name).to_owned(), *drops));
            names.collect::<Vec<_>>()
        };
        let none = found(&[]);
        assert_eq!(references(Loader::Dotenv, text), none);
        assert_eq!(references(Loader::Compose, "V='$A'"), none);
        let all = found(&[("A", true), ("B", true), ("C", false)]);
        assert_eq!(references(Loader::Vite, text), all);
        assert_eq!(references(Loader::PythonDotenv, text), all[1..]);
        assert_eq!(references(Loader::Phpdotenv, text), found(&[("B", false)]));
    }

    proptest! {
        #[test]
        fn any_text_can_be_read(text in "([VB]=)?[VB$\\\\{}:+\\-?=#'\"` \té\nn]{0,60}") {
            let shell = BTreeMap::from([("B".to_owned(), "$V${B".to_owned())]);
            for loader in ALL {
                read(loader, &[&text, "V=${B}$V\nB=é$V"], &shell);
            }
        }
    }
}
