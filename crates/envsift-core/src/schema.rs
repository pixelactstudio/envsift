//! `.env.example` and `.env.schema` files with @env-spec style decorator comments.
//!
//! Comments directly above a variable (no blank line in between) describe it. Lines that start
//! with `@` hold decorators; other comment lines become the description. Decorators can also
//! follow the value as an inline comment (`PORT=3000 # @type=port`).
//!
//! ```text
//! # @defaultRequired=false
//! # ---
//!
//! # Connection string for the main database.
//! # @required @sensitive @from compose:db
//! DATABASE_URL=
//! SESSION_SECRET= # @generate hex:32
//! ```
//!
//! Supported decorators: `@required`, `@optional`, `@sensitive`, `@public`, `@type=<type>`,
//! `@docs <url>`, `@pattern <regex>` (takes the rest of the line), `@generate hex:N|base64:N|uuid`
//! and `@from compose:<service>`. Comment blocks before the first variable form the header, which
//! may set `@defaultRequired` and `@defaultSensitive`. The documented syntax of Varlock's
//! `.env.schema` files is read too: `@type=string(startsWith=sk_)`, `@type=enum(a, b)`,
//! `@docs(https://...)`, `@required=forEnv(dev)`, `@defaultRequired=infer` and values such as
//! `exec("...")`, which are never used as a default.
//!
//! Most example files have no decorators, so [`parse`] also reads what people write for people:
//! section headings, "optional", links and `openssl rand -base64 32`. [`Certainty`] says where
//! the answer to "is it required" comes from.
//!
//! Everything here is pure: parsing never touches the file system, and [`Generate::generate_with`]
//! takes its random bytes from the caller.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use regex::Regex;
use serde::Serialize;

use self::comments::Notes;
use self::decorators::{Decorators, Defaults};
use self::sections::{Change, Heading};
use crate::parser;
use crate::rules::{known_var, rules};
use crate::text::is_env_name;

mod comments;
mod decorators;
mod sections;

/// Largest number of random bytes `@generate` accepts.
pub const MAX_GENERATE_BYTES: usize = 1024;

/// Kind of value a variable holds (`@type=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueType {
    /// Any text.
    #[default]
    String,
    /// A URL with a scheme, for example `https://example.com` or `postgres://...`.
    Url,
    /// A TCP port, 1 to 65535.
    Port,
    /// An email address.
    Email,
    /// Any number.
    Number,
    /// A whole number.
    Integer,
    /// `true`/`false`, `1`/`0`, `yes`/`no` or `on`/`off`.
    Boolean,
    /// A UUID such as `123e4567-e89b-12d3-a456-426614174000`.
    Uuid,
    /// Hex digits.
    Hex,
    /// Base64 or base64url text.
    Base64,
    /// A JSON document.
    Json,
}

impl ValueType {
    /// The type named in `@type=<name>`, or `None` for unknown names.
    pub fn from_name(name: &str) -> Option<Self> {
        let value_type = match name.trim().to_ascii_lowercase().as_str() {
            "string" | "str" | "text" => Self::String,
            "url" | "uri" => Self::Url,
            "port" => Self::Port,
            "email" => Self::Email,
            "number" | "float" => Self::Number,
            "integer" | "int" => Self::Integer,
            "boolean" | "bool" => Self::Boolean,
            "uuid" => Self::Uuid,
            "hex" => Self::Hex,
            "base64" => Self::Base64,
            "json" => Self::Json,
            _ => return None,
        };
        Some(value_type)
    }

    /// Lowercase name, as in `@type=`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Url => "url",
            Self::Port => "port",
            Self::Email => "email",
            Self::Number => "number",
            Self::Integer => "integer",
            Self::Boolean => "boolean",
            Self::Uuid => "uuid",
            Self::Hex => "hex",
            Self::Base64 => "base64",
            Self::Json => "json",
        }
    }

    /// Checks a non-empty value. The error is a short message without the value.
    pub fn check(self, value: &str) -> Result<(), String> {
        let ok = match self {
            Self::String => true,
            Self::Url => is_url(value),
            Self::Port => value.parse::<u16>().is_ok_and(|port| port > 0),
            Self::Email => is_email(value),
            Self::Number => value.parse::<f64>().is_ok_and(f64::is_finite),
            Self::Integer => value.parse::<i64>().is_ok(),
            Self::Boolean => is_boolean(value),
            Self::Uuid => is_uuid(value),
            Self::Hex => value.chars().all(|c| c.is_ascii_hexdigit()),
            Self::Base64 => is_base64(value),
            Self::Json => serde_json::from_str::<serde_json::Value>(value).is_ok(),
        };
        if ok {
            return Ok(());
        }
        let message = match self {
            Self::Url => "expected a URL such as https://example.com",
            Self::Port => "expected a port between 1 and 65535",
            Self::Email => "expected an email address",
            Self::Number => "expected a number",
            Self::Integer => "expected a whole number",
            Self::Boolean => "expected true or false",
            Self::Uuid => "expected a UUID",
            Self::Hex => "expected hex digits",
            Self::Base64 => "expected base64 text",
            Self::Json => "expected JSON",
            Self::String => "invalid value",
        };
        Err(message.to_owned())
    }
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How to generate a value (`@generate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", content = "bytes", rename_all = "lowercase")]
pub enum Generate {
    /// `N` random bytes as hex (`2N` characters).
    Hex(usize),
    /// `N` random bytes as standard base64.
    Base64(usize),
    /// A random UUID (version 4).
    Uuid,
}

/// The system random number generator failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("could not get random bytes: {0}")]
pub struct GenerateError(String);

impl Generate {
    /// Parses `hex:32`, `base64:32` or `uuid`.
    pub fn parse(spec: &str) -> Option<Self> {
        let spec = spec.trim();
        if spec.eq_ignore_ascii_case("uuid") {
            return Some(Self::Uuid);
        }
        let (kind, bytes) = spec.split_once(':')?;
        let bytes: usize = bytes.trim().parse().ok()?;
        if bytes == 0 || bytes > MAX_GENERATE_BYTES {
            return None;
        }
        match kind.trim().to_ascii_lowercase().as_str() {
            "hex" => Some(Self::Hex(bytes)),
            "base64" => Some(Self::Base64(bytes)),
            _ => None,
        }
    }

    /// How a comment says to make a value, for example `openssl rand -base64 32`.
    pub fn in_comment(text: &str) -> Option<Self> {
        comments::generator(text)
    }

    /// Number of random bytes needed.
    pub fn byte_len(self) -> usize {
        match self {
            Self::Hex(bytes) | Self::Base64(bytes) => bytes,
            Self::Uuid => 16,
        }
    }

    /// Builds the value from random bytes supplied by `fill`.
    pub fn generate_with<F>(self, mut fill: F) -> String
    where
        F: FnMut(&mut [u8]),
    {
        let mut bytes = vec![0_u8; self.byte_len()];
        fill(&mut bytes);
        match self {
            Self::Hex(_) => hex(&bytes),
            Self::Base64(_) => STANDARD.encode(&bytes),
            Self::Uuid => uuid_v4(&bytes),
        }
    }

    /// Builds the value from the system random number generator.
    pub fn generate(self) -> Result<String, GenerateError> {
        let mut bytes = vec![0_u8; self.byte_len()];
        getrandom::fill(&mut bytes).map_err(|error| GenerateError(error.to_string()))?;
        Ok(self.generate_with(|target| target.copy_from_slice(&bytes)))
    }
}

impl fmt::Display for Generate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hex(bytes) => write!(f, "hex:{bytes}"),
            Self::Base64(bytes) => write!(f, "base64:{bytes}"),
            Self::Uuid => f.write_str("uuid"),
        }
    }
}

/// Where [`SchemaItem::required`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Certainty {
    /// The file does not say.
    Unknown,
    /// A comment or a section heading says so in words.
    Comment,
    /// A decorator says so, or the file uses decorators and this is their documented default.
    Decorator,
}

/// One variable from the example or schema file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaItem {
    /// Variable name.
    pub name: String,
    /// 1-based line of the assignment.
    pub line: usize,
    /// Value in the file (often a placeholder).
    #[serde(skip)]
    pub example: String,
    /// Comment text above the variable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Heading of the group the variable is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// Whether a value is needed. True when the file does not say.
    pub required: bool,
    /// Where `required` comes from.
    pub certainty: Certainty,
    /// Whether the value is a secret (hidden input, never shown).
    pub sensitive: bool,
    /// Kind of value.
    #[serde(rename = "type")]
    pub value_type: ValueType,
    /// The only values allowed (`@type=enum(...)`), empty when any value is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// Where to get a value: `@docs`, or a link in the comments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
    /// Regular expression the whole value must match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// How to generate a value (`@generate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generate: Option<Generate>,
    /// How a comment says to generate a value, for example `openssl rand -base64 32`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generate_hint: Option<Generate>,
    /// Compose service that provides the value (`@from compose:<service>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_compose: Option<String>,
}

impl SchemaItem {
    /// The value in the file when it is a usable default: not empty and not a placeholder such as
    /// `your-api-key` or `changeme`. A secret needs a real value: `secret` is no default for a
    /// token, and credentials for a remote server are not for everybody.
    pub fn default_value(&self) -> Option<&str> {
        let value = self.example.trim();
        if value.is_empty() || is_placeholder(value) {
            return None;
        }
        // Blanks and line breaks at the ends were in quotes: a private key needs its last one.
        let local_password = LOCAL_PASSWORD_ENDINGS
            .iter()
            .any(|ending| self.name.ends_with(ending));
        let weak = self.sensitive && !local_password && rules().is_weak_value(value);
        let remote_credentials = split_url(value)
            .is_some_and(|url| url.password.is_some() && !is_private_host(url.host));
        (!weak && !remote_credentials).then_some(self.example.as_str())
    }

    /// Whether the default is a connection URL with stand-in credentials, such as
    /// `postgres://user:password@localhost:5432/mydb`. A better source should win.
    pub fn default_is_template(&self) -> bool {
        self.default_value().and_then(split_url).is_some_and(|url| {
            let stand_in = |part: Option<&str>| part.is_some_and(|part| STAND_INS.contains(&part));
            stand_in(url.user) || stand_in(url.password)
        })
    }

    /// Checks a value against `@required`, `@type` and `@pattern`. Errors never contain the
    /// value.
    pub fn validate(&self, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return if self.required {
                Err("a value is required".to_owned())
            } else {
                Ok(())
            };
        }
        self.value_type.check(value)?;
        if !self.choices.is_empty() && !self.choices.iter().any(|choice| choice == value) {
            return Err(format!("expected one of {}", self.choices.join(", ")));
        }
        if let Some(pattern) = &self.pattern {
            if let Some(regex) = full_match_regex(pattern) {
                if !regex.is_match(value) {
                    return Err(format!("must match {pattern}"));
                }
            }
        }
        Ok(())
    }
}

/// A problem with a decorator. Parsing continues and ignores the decorator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaWarning {
    /// 1-based line.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

/// Every variable in an example or schema file, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Schema {
    /// Variables in file order.
    pub items: Vec<SchemaItem>,
    /// Decorators that were ignored.
    pub warnings: Vec<SchemaWarning>,
}

impl Schema {
    /// The item for `name`.
    pub fn get(&self, name: &str) -> Option<&SchemaItem> {
        self.items.iter().find(|item| item.name == name)
    }

    /// Variable names in file order.
    pub fn names(&self) -> Vec<&str> {
        self.items.iter().map(|item| item.name.as_str()).collect()
    }

    /// Adds `other` (for example `.env.schema`) on top of this schema. Its items replace items
    /// with the same name, keeping what only this file says: the example value, the section, the
    /// description and where to get a value.
    pub fn merge(&mut self, other: Schema) {
        for mut item in other.items {
            match self.items.iter_mut().find(|known| known.name == item.name) {
                Some(known) => {
                    if item.example.is_empty() {
                        item.example = std::mem::take(&mut known.example);
                    }
                    item.section = item.section.or_else(|| known.section.take());
                    item.description = item.description.or_else(|| known.description.take());
                    item.docs = item.docs.or_else(|| known.docs.take());
                    item.generate_hint = item.generate_hint.or(known.generate_hint);
                    *known = item;
                }
                None => self.items.push(item),
            }
        }
        self.warnings.extend(other.warnings);
    }
}

/// One comment line without its `#`.
#[derive(Debug, Clone, Copy)]
struct Comment<'a> {
    /// 1-based line.
    line: usize,
    text: &'a str,
}

/// A variable before the whole file is known.
struct Draft<'a> {
    name: &'a str,
    line: usize,
    example: String,
    decorators: Decorators,
    notes: Notes,
    heading: Option<Heading>,
    run: usize,
}

/// Variables without a blank line between them, and the short title above the first one.
#[derive(Debug, Default)]
struct Run {
    title: Option<Heading>,
    members: usize,
}

/// Parses an example file.
pub fn parse(text: &str) -> Schema {
    parse_file(text, false)
}

/// Parses an env-spec file (`.env.schema`), where every variable is required unless the file
/// says otherwise.
pub fn parse_env_schema(text: &str) -> Schema {
    parse_file(text, true)
}

fn parse_file(text: &str, env_spec: bool) -> Schema {
    let mut warnings = Vec::new();
    let mut defaults = Defaults::default();
    let (drafts, runs) = read_drafts(text, &mut defaults, &mut warnings);
    let decorated =
        env_spec || defaults.is_set() || drafts.iter().any(|draft| draft.decorators.used);
    let mut items: Vec<SchemaItem> = Vec::new();
    for draft in drafts {
        // A title above a single variable describes that variable, not a group.
        let title = runs
            .get(draft.run)
            .filter(|run| run.members > 1)
            .and_then(|run| run.title.clone());
        let item = build_item(draft, title, &defaults, decorated, env_spec);
        items.retain(|known| known.name != item.name);
        items.push(item);
    }
    Schema { items, warnings }
}

fn read_drafts<'a>(
    text: &'a str,
    defaults: &mut Defaults,
    warnings: &mut Vec<SchemaWarning>,
) -> (Vec<Draft<'a>>, Vec<Run>) {
    let document = parser::parse(text);
    let mut drafts: Vec<Draft<'a>> = Vec::new();
    let mut runs: Vec<Run> = Vec::new();
    let mut block: Vec<Comment<'a>> = Vec::new();
    let mut heading: Option<Heading> = None;
    let mut run_open = false;

    for (index, raw) in text.lines().enumerate() {
        let line_number = index + 1;
        let line = raw.trim();
        if document.is_content(line_number) {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            block.push(Comment {
                line: line_number,
                text: comment.trim(),
            });
            continue;
        }
        let name = assignment_name(line);
        let (change, rest) = sections::split(&block, name.is_none());
        if drafts.is_empty() {
            let header_len = if name.is_some() { rest } else { block.len() };
            defaults.read(&block[..header_len], warnings);
        }
        let new_section = matches!(change, Change::Open(_));
        match change {
            Change::Keep => {}
            Change::Close => heading = None,
            Change::Open(opened) => heading = Some(opened),
        }
        let Some(name) = name else {
            block.clear();
            run_open = false;
            continue;
        };

        let comments = &block[rest..];
        let same_service = comments.is_empty()
            && drafts
                .last()
                .is_some_and(|last| service_word(last.name) == service_word(name));
        if new_section || runs.is_empty() || !(run_open || same_service) {
            runs.push(Run {
                title: comments
                    .first()
                    .and_then(|first| sections::title(first.text)),
                members: 0,
            });
        }
        if let Some(run) = runs.last_mut() {
            run.members += 1;
        }
        run_open = true;

        let inline = inline_comment(line);
        let mut decorators = Decorators::default();
        for comment in comments {
            if comment.text.starts_with('@') {
                decorators.read(*comment, warnings);
            }
        }
        if let Some(text) = inline.filter(|text| text.starts_with('@')) {
            decorators.read(
                Comment {
                    line: line_number,
                    text,
                },
                warnings,
            );
        }
        let entry = document
            .entries
            .iter()
            .find(|entry| entry.line == line_number && entry.key == name);
        drafts.push(Draft {
            name,
            line: line_number,
            example: entry.map_or_else(String::new, |entry| entry.value.as_str().to_owned()),
            decorators,
            notes: comments::read(name, comments, inline),
            heading: heading.clone(),
            run: runs.len() - 1,
        });
        block.clear();
    }
    (drafts, runs)
}

fn build_item(
    draft: Draft<'_>,
    title: Option<Heading>,
    defaults: &Defaults,
    decorated: bool,
    env_spec: bool,
) -> SchemaItem {
    let Draft {
        name,
        line,
        mut example,
        decorators,
        notes,
        heading,
        ..
    } = draft;
    let mut generate = decorators.generate;
    // Varlock works these values out when the app starts, so nobody has to fill them in.
    let mut computed = env_spec && example.contains('$');
    if let Some((function, arguments)) = value_function(&example) {
        generate = generate.or_else(|| random_function(function, arguments));
        computed = generate.is_none();
    }
    if computed || value_function(&example).is_some() {
        example = String::new();
    }

    let in_words = notes
        .required
        .or(title.as_ref().and_then(|title| title.required))
        .or(heading.as_ref().and_then(|heading| heading.required))
        .filter(|_| !env_spec);
    let (required, certainty) = if computed {
        (false, Certainty::Decorator)
    } else if let Some(required) = decorators.required.or_else(|| defaults.required(&example)) {
        (required, Certainty::Decorator)
    } else if let Some(required) = in_words {
        (required, Certainty::Comment)
    } else if decorated {
        (true, Certainty::Decorator)
    } else {
        (true, Certainty::Unknown)
    };
    let generate_hint = notes.generate.filter(|_| is_generated_name(name));
    let sensitive = decorators
        .sensitive
        .or_else(|| defaults.sensitive(name))
        .unwrap_or_else(|| generate.is_some() || generate_hint.is_some() || looks_secret(name));
    SchemaItem {
        name: name.to_owned(),
        line,
        example,
        description: notes.description,
        section: title.or(heading).map(|heading| heading.title),
        required,
        certainty,
        sensitive,
        value_type: decorators.value_type.unwrap_or_default(),
        choices: decorators.choices,
        docs: decorators.docs.or(notes.link),
        pattern: decorators.pattern,
        generate,
        generate_hint,
        from_compose: decorators.from_compose,
    }
}

/// First word of a name without a public prefix: `STRIPE` for `NEXT_PUBLIC_STRIPE_KEY`.
pub fn service_word(name: &str) -> &str {
    let name = rules()
        .public_prefix(name)
        .and_then(|public| name.strip_prefix(public.prefix.as_str()))
        .unwrap_or(name);
    name.split('_')
        .find(|word| !word.is_empty())
        .unwrap_or(name)
}

/// Whether a value for this name can be made up: keys and secrets, not URLs or host names.
fn is_generated_name(name: &str) -> bool {
    looks_secret(name)
        || GENERATED_ENDINGS
            .iter()
            .any(|ending| name.ends_with(ending))
}

/// Whether input for this name should be hidden.
fn looks_secret(name: &str) -> bool {
    if let Some(known) = known_var(name) {
        return known.sensitive;
    }
    let measure = name
        .rsplit('_')
        .next()
        .is_some_and(|last| MEASURES.contains(&last));
    if measure || rules().public_prefix(name).is_some() {
        return false;
    }
    let public_key = ["PUBLIC", "PUBLISHABLE", "SITE"]
        .iter()
        .any(|word| name.split('_').any(|part| part == *word));
    rules().is_secret_name(name)
        || SECRET_ENDINGS.iter().any(|ending| name.ends_with(ending))
        || (name.ends_with("_KEY") && !public_key)
}

/// `name(arguments)`, an env-spec value that is computed when the app starts.
fn value_function(value: &str) -> Option<(&str, &str)> {
    let (name, arguments) = value.trim().strip_suffix(')')?.split_once('(')?;
    let is_name =
        name == "$" || (name.starts_with(|c: char| c.is_ascii_alphabetic()) && is_env_name(name));
    is_name.then_some((name, arguments))
}

/// `randomHex(32)` (characters) and `randomUuid()` as generators.
fn random_function(name: &str, arguments: &str) -> Option<Generate> {
    match name {
        "randomUuid" => Some(Generate::Uuid),
        "randomHex" => {
            let mut arguments = arguments.split(',').map(str::trim);
            let length = arguments.next().filter(|length| !length.is_empty());
            let length: usize = length.unwrap_or("32").parse().ok()?;
            let bytes = if arguments.any(|argument| argument == "bytes=true") {
                length
            } else {
                length.div_ceil(2)
            };
            Generate::parse(&format!("hex:{bytes}"))
        }
        _ => None,
    }
}

/// `KEY` from `KEY=value` or `export KEY=value`.
fn assignment_name(line: &str) -> Option<&str> {
    let line = line.strip_prefix("export ").map_or(line, str::trim_start);
    let (name, _) = line.split_once('=')?;
    let name = name.trim();
    is_env_name(name).then_some(name)
}

/// The comment after a value: `KEY=value # comment`, skipping `#` inside quotes.
fn inline_comment(line: &str) -> Option<&str> {
    let (_, raw) = line.split_once('=')?;
    let value = raw.trim_start();
    let spaced = value.len() != raw.len();
    let offset = line.len() - value.len();
    let rest_start = match value.chars().next() {
        Some(quote @ ('"' | '\'' | '`')) => {
            let close = value[1..].find(quote)?;
            close + 2
        }
        _ => 0,
    };
    let rest = &value[rest_start..];
    let hash = rest
        .char_indices()
        .find(|&(at, c)| c == '#' && (at == 0 || rest[..at].ends_with([' ', '\t'])))
        .map(|(at, _)| at)?;
    if rest_start == 0 && hash == 0 && !spaced {
        // `KEY=#value` is a value, not a comment.
        return None;
    }
    let start = offset + rest_start + hash + 1;
    Some(line[start..].trim())
}

fn full_match_regex(pattern: &str) -> Option<Regex> {
    Regex::new(&format!("^(?:{pattern})$")).ok()
}

/// Compiles a pattern written in this crate. Tests run every one of them.
#[allow(clippy::expect_used)]
pub(crate) fn constant_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in patterns are valid")
}

/// Words that mark a value in an example file as a placeholder, at the start of a word.
const PLACEHOLDER_WORDS: &[&str] = &[
    "changeit",
    "changeme",
    "changethis",
    "example",
    "fixme",
    "placeholder",
    "replace",
    "your",
];

/// First words of a placeholder such as `change-me` or `insert key here`.
const PLACEHOLDER_VERBS: &[&str] = &["change", "insert"];

/// Text that marks a placeholder anywhere.
const PLACEHOLDER_PARTS: &[&str] = &["xxx", "<", "..."];

/// Users and passwords that stand for "put yours here" in connection URLs.
const STAND_INS: &[&str] = &[
    "johndoe",
    "mypassword",
    "myuser",
    "pass",
    "password",
    "randompassword",
    "user",
    "username",
];

/// Names of passwords for services that developers run themselves, where `password` works.
const LOCAL_PASSWORD_ENDINGS: &[&str] = &["PASSWORD", "_PASS", "_PWD"];

/// Name endings of secrets, besides the names in the shared rules.
const SECRET_ENDINGS: &[&str] = &["_PASS", "_PEPPER", "_PWD", "_SALT"];

/// Last words of names that hold a number, such as `ACCESS_TOKEN_EXPIRE_MINUTES`.
const MEASURES: &[&str] = &[
    "COUNT", "DAYS", "HOURS", "LENGTH", "LIMIT", "MINUTES", "MS", "SECONDS", "SIZE", "TIMEOUT",
    "TTL",
];

/// Name endings of values that are random text, besides secrets.
const GENERATED_ENDINGS: &[&str] = &["KEY", "PEPPER", "SALT", "SECRET", "TOKEN"];

/// Whether a value from an example file is a placeholder rather than a usable default.
pub fn is_placeholder(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    let mut words = lower.split(|c: char| !c.is_ascii_alphanumeric());
    let first = words.next().unwrap_or_default();
    let starts = |word: &str| {
        PLACEHOLDER_WORDS
            .iter()
            .any(|start| word.starts_with(start))
    };
    lower == "todo"
        || PLACEHOLDER_PARTS.iter().any(|part| lower.contains(part))
        || (PLACEHOLDER_VERBS.contains(&first) && first != lower)
        || starts(first)
        || words.any(starts)
}

/// The parts of a URL such as `postgres://user:password@localhost:5432/app`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrlParts<'a> {
    /// `postgres`.
    pub scheme: &'a str,
    /// User name, when there is one.
    pub user: Option<&'a str>,
    /// Password, when there is one that is not empty.
    pub password: Option<&'a str>,
    /// Host without the port. The first one when there are several.
    pub host: &'a str,
    /// Port, when the URL has one.
    pub port: Option<u16>,
    /// Everything after the host and port.
    pub path: &'a str,
}

/// Splits a URL into its parts. Never fails on odd credentials; they are only kept as text.
pub fn split_url(value: &str) -> Option<UrlParts<'_>> {
    let value = value.trim();
    if !is_url(value) {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let (credentials, hosts) = match authority.rsplit_once('@') {
        Some((credentials, hosts)) => (Some(credentials), hosts),
        None => (None, authority),
    };
    let (user, password) = credentials
        .map(|text| text.split_once(':').unwrap_or((text, "")))
        .unzip();
    let first = hosts.split(',').next().unwrap_or_default();
    let ipv6 = first
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'));
    let (host, port) = if let Some((host, after)) = ipv6 {
        (host, after.strip_prefix(':'))
    } else {
        first
            .split_once(':')
            .map_or((first, None), |(host, port)| (host, Some(port)))
    };
    Some(UrlParts {
        scheme,
        user: user.filter(|user| !user.is_empty()),
        password: password.filter(|password| !password.is_empty()),
        host,
        port: port.and_then(|port| port.parse().ok()),
        path,
    })
}

/// Whether a host is this machine.
pub fn is_loopback(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "::1"
        || host == "0.0.0.0"
        || (host.starts_with("127.") && host.parse::<std::net::Ipv4Addr>().is_ok())
}

/// Whether a host only works on this machine or in a Docker network (`db`, `redis`).
pub fn is_private_host(host: &str) -> bool {
    is_loopback(host) || host == "host.docker.internal" || !host.contains(['.', ':'])
}

fn is_url(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    let scheme_ok = scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    scheme_ok && !rest.is_empty() && !value.chars().any(char::is_whitespace)
}

fn is_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !value.chars().any(char::is_whitespace)
}

fn is_boolean(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "false" | "1" | "0" | "yes" | "no" | "on" | "off"
    )
}

fn is_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    groups.len() == lengths.len()
        && groups
            .iter()
            .zip(lengths)
            .all(|(group, len)| group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_base64(value: &str) -> bool {
    [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .any(|engine| engine.decode(value).is_ok())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}

/// Formats 16 random bytes as a version 4 UUID.
fn uuid_v4(bytes: &[u8]) -> String {
    let mut bytes: [u8; 16] = std::array::from_fn(|index| bytes.get(index).copied().unwrap_or(0));
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let text = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &text[0..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = "\
# Connection string for the main database.
# Ask in #backend for access.
# @required @sensitive @from compose:db
DATABASE_URL=

# @optional @type=port
PORT=3000 # the dev server port

SESSION_SECRET= # @generate hex:32
# @docs https://docs.stripe.com/keys
# @pattern ^sk_(test|live)_[A-Za-z0-9]+$
STRIPE_SECRET_KEY=sk_test_your_key_here

# @type=email @optional
ADMIN_EMAIL=admin@example.com
";

    fn item<'a>(schema: &'a Schema, name: &str) -> &'a SchemaItem {
        schema.get(name).unwrap()
    }

    #[test]
    fn reads_decorators_and_descriptions() {
        let schema = parse(EXAMPLE);
        assert_eq!(
            schema.names(),
            [
                "DATABASE_URL",
                "PORT",
                "SESSION_SECRET",
                "STRIPE_SECRET_KEY",
                "ADMIN_EMAIL"
            ]
        );
        assert_eq!(schema.warnings, Vec::<SchemaWarning>::new());

        let database = item(&schema, "DATABASE_URL");
        assert!(database.required && database.sensitive);
        assert_eq!(database.from_compose.as_deref(), Some("db"));
        assert_eq!(
            database.description.as_deref(),
            Some("Connection string for the main database. Ask in #backend for access.")
        );
        assert_eq!(database.line, 4);

        let port = item(&schema, "PORT");
        assert!(!port.required);
        assert_eq!(port.value_type, ValueType::Port);
        assert_eq!(port.example, "3000");
        assert_eq!(port.default_value(), Some("3000"));

        let secret = item(&schema, "SESSION_SECRET");
        assert_eq!(secret.generate, Some(Generate::Hex(32)));
        assert!(secret.sensitive, "inferred from the name");

        let stripe = item(&schema, "STRIPE_SECRET_KEY");
        assert_eq!(stripe.docs.as_deref(), Some("https://docs.stripe.com/keys"));
        assert_eq!(
            stripe.pattern.as_deref(),
            Some("^sk_(test|live)_[A-Za-z0-9]+$")
        );
        assert_eq!(
            stripe.default_value(),
            None,
            "placeholders are not defaults"
        );

        let email = item(&schema, "ADMIN_EMAIL");
        assert_eq!(email.value_type, ValueType::Email);
        assert!(!email.required);
    }

    #[test]
    fn blank_lines_detach_comments() {
        let schema = parse("# @optional\n\nA=1\n");
        assert!(item(&schema, "A").required);
        assert_eq!(item(&schema, "A").description, None);
    }

    #[test]
    fn header_sets_defaults() {
        let text = "# @defaultRequired=false @defaultSensitive\n# ---\n\nA=\n# @required\nB=\n";
        let schema = parse(text);
        assert!(!item(&schema, "A").required);
        assert!(item(&schema, "A").sensitive);
        assert!(item(&schema, "B").required);
    }

    #[test]
    fn supports_argument_styles() {
        let text = "# @type(url) @docs=https://a.example/b @generate base64:16\nA=\n\
                    # @pattern=/^[a-z]+$/\nB=\n# @sensitive=false\nAPI_TOKEN=\n";
        let schema = parse(text);
        let a = item(&schema, "A");
        assert_eq!(a.value_type, ValueType::Url);
        assert_eq!(a.docs.as_deref(), Some("https://a.example/b"));
        assert_eq!(a.generate, Some(Generate::Base64(16)));
        assert_eq!(item(&schema, "B").pattern.as_deref(), Some("^[a-z]+$"));
        assert!(!item(&schema, "API_TOKEN").sensitive);
        let measured = parse("ACCESS_TOKEN_EXPIRE_MINUTES=60\nACCESS_TOKEN=\n");
        assert!(!item(&measured, "ACCESS_TOKEN_EXPIRE_MINUTES").sensitive);
        assert!(item(&measured, "ACCESS_TOKEN").sensitive);
    }

    #[test]
    fn warns_about_bad_decorators() {
        let text = "# @type=colour @generate hex:0 @from docker:db @requird\nA=\n";
        let schema = parse(text);
        let messages: Vec<&str> = schema
            .warnings
            .iter()
            .map(|warning| warning.message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "unknown @type `colour`",
                "@generate expects hex:N, base64:N or uuid (N from 1 to 1024)",
                "@from expects compose:<service>",
                "unknown decorator @requird; did you mean @required?",
            ]
        );
        assert!(schema.warnings.iter().all(|warning| warning.line == 1));
    }

    #[test]
    fn tags_that_are_not_decorators_are_fine() {
        let text = "# @see https://example.com/keys\n# @octocat owns this key\n\
                    # @internal @icon=mdi:key @deprecated\nAPI_KEY=\n";
        let schema = parse(text);
        assert_eq!(schema.warnings, []);
        let key = item(&schema, "API_KEY");
        assert_eq!(key.docs.as_deref(), Some("https://example.com/keys"));
        assert_eq!(key.description, None);
        assert_eq!(key.certainty, Certainty::Unknown);
    }

    #[test]
    fn reads_files_written_for_people() {
        let text = "\
# - DATABASE *********************************
DATABASE_URL=\"postgresql://postgres:@localhost:5450/calendso\"
# **********************************************

#   - NEXTAUTH
# @see: https://next-auth.example/configuration
# You can use: `openssl rand -base64 32` to generate one
NEXTAUTH_SECRET=

# Stripe – used for subscriptions
NEXT_PUBLIC_STRIPE_KEY=
STRIPE_PRIVATE_KEY=            # sk_test_...

STRIPE_WEBHOOK_SECRET=

# **********************************************

# Optional: get a token at https://sentry.example/tokens
SENTRY_AUTH_TOKEN=
";
        let schema = parse(text);
        assert_eq!(schema.warnings, []);
        let sections: Vec<Option<&str>> = schema
            .items
            .iter()
            .map(|item| item.section.as_deref())
            .collect();
        let stripe = Some("Stripe");
        assert_eq!(
            sections,
            [
                Some("DATABASE"),
                Some("NEXTAUTH"),
                stripe,
                stripe,
                stripe,
                None
            ]
        );

        let database = item(&schema, "DATABASE_URL");
        assert!(database.sensitive);
        assert!(
            database.default_value().is_some(),
            "a local URL is a default"
        );
        assert_eq!(database.certainty, Certainty::Unknown);

        let secret = item(&schema, "NEXTAUTH_SECRET");
        assert_eq!(secret.generate, None);
        assert_eq!(secret.generate_hint, Some(Generate::Base64(32)));
        let docs = "https://next-auth.example/configuration";
        assert_eq!(secret.docs.as_deref(), Some(docs));

        assert!(!item(&schema, "NEXT_PUBLIC_STRIPE_KEY").sensitive);
        let private = item(&schema, "STRIPE_PRIVATE_KEY");
        assert!(private.sensitive);
        assert_eq!(private.example, "");
        assert_eq!(private.description.as_deref(), Some("sk_test_..."));

        let sentry = item(&schema, "SENTRY_AUTH_TOKEN");
        assert!(!sentry.required);
        assert_eq!(sentry.certainty, Certainty::Comment);
    }

    #[test]
    fn headings_say_what_is_required() {
        let text = "####\n### REQUIRED ###\n####\n\nA_KEY=\n# (optional)\nB_KEY=\n\n\
                    ####\n### OPTIONAL ###\n####\n\nC_KEY=\n";
        let schema = parse(text);
        let required: Vec<bool> = schema.items.iter().map(|item| item.required).collect();
        assert_eq!(required, [true, false, false]);
        assert!(
            schema
                .items
                .iter()
                .all(|item| item.certainty == Certainty::Comment)
        );
    }

    #[test]
    fn reads_env_spec_files() {
        let text = "\
# @defaultSensitive=inferFromPrefix(PUBLIC_)
# @currentEnv=$APP_ENV
# ---

# @type=enum(development, staging, production)
APP_ENV=development

# @type=string(startsWith=sk_, minLength=10) # the server key
# @docs(\"Stripe keys\", https://stripe.example/keys)
STRIPE_KEY=

# @type=url(prependHttps=true) @required=forEnv(production)
PUBLIC_SITE=
# @required=forEnv(dev)
QUEUE=
TOKEN=exec('op read \"op://dev/token\"')
FULL_URL=https://$PUBLIC_SITE/api
# @sensitive={preventLeaks=false}
SESSION=randomHex(32)
";
        let schema = parse_env_schema(text);
        assert_eq!(schema.warnings, []);
        let app = item(&schema, "APP_ENV");
        assert_eq!(app.choices, ["development", "staging", "production"]);
        assert!(app.validate("test").is_err());
        assert_eq!(app.default_value(), Some("development"));

        let stripe = item(&schema, "STRIPE_KEY");
        assert!(stripe.required && stripe.sensitive);
        assert_eq!(stripe.docs.as_deref(), Some("https://stripe.example/keys"));
        assert!(stripe.validate("pk_1").is_err());
        assert_eq!(stripe.validate("sk_1"), Ok(()));

        let site = item(&schema, "PUBLIC_SITE");
        assert!(!site.required && !site.sensitive);
        assert_eq!(site.validate("example.com"), Ok(()));
        assert!(item(&schema, "QUEUE").required);
        for computed in ["TOKEN", "FULL_URL"] {
            let computed = item(&schema, computed);
            assert!(!computed.required && computed.default_value().is_none());
        }
        let session = item(&schema, "SESSION");
        assert_eq!(session.generate, Some(Generate::Hex(16)));
        assert_eq!(session.default_value(), None);
    }

    #[test]
    fn infers_required_from_values() {
        let schema = parse("# @defaultRequired=infer\n\nA=1\nB=\n");
        assert!(item(&schema, "A").required);
        assert!(!item(&schema, "B").required);
    }

    #[test]
    fn picks_usable_defaults() {
        let usable = [
            ("DB_USERNAME", "admin"),
            ("DB_NAME", "todo-app"),
            ("DB_PASSWORD", "password"),
            ("NODE_ENV", "test"),
            ("CRON_API_KEY", "0cc0e6c35519bba6"),
            ("RATES_API", "https://api.exchangerates.test"),
            ("REDIS_URL", "redis://:secret@cache:6379"),
        ];
        for (name, value) in usable {
            let schema = parse(&format!("{name}={value}\n"));
            assert_eq!(item(&schema, name).default_value(), Some(value), "{name}");
        }
        let quoted = parse("KEY=\"one\\ntwo\\n\"\nPREFIX=' > '\nPLAIN= a \n");
        for (name, value) in [("KEY", "one\ntwo\n"), ("PREFIX", " > "), ("PLAIN", "a")] {
            assert_eq!(item(&quoted, name).default_value(), Some(value), "{name}");
        }
        let unusable = [
            ("AUTH_SECRET", "secret"),
            ("API_TOKEN", "change-me"),
            ("DATABASE_URL", "postgres://app:hunter2@db.acme.test/app"),
            ("SITE_URL", "https://example.com"),
        ];
        for (name, value) in unusable {
            let schema = parse(&format!("{name}={value}\n"));
            assert_eq!(item(&schema, name).default_value(), None, "{name}");
        }
        let template = "DATABASE_URL=postgres://johndoe:randompassword@localhost:5432/mydb\n";
        assert!(item(&parse(template), "DATABASE_URL").default_is_template());
    }

    #[test]
    fn splits_urls() {
        let url = split_url("postgres://app:p@ss@localhost:5433/shop?ssl=1").unwrap();
        assert_eq!((url.scheme, url.user), ("postgres", Some("app")));
        assert_eq!((url.password, url.host), (Some("p@ss"), "localhost"));
        assert_eq!((url.port, url.path), (Some(5433), "/shop?ssl=1"));
        let blank = split_url("postgres://postgres:@localhost/app").unwrap();
        assert_eq!((blank.password, blank.port), (None, None));
        let ipv6 = split_url("redis://[::1]:6379").unwrap();
        assert_eq!((ipv6.host, ipv6.port), ("::1", Some(6379)));
        assert_eq!(split_url("not a url"), None);
        assert!(is_loopback("127.0.0.1") && is_loopback("LOCALHOST"));
        assert!(!is_loopback("127.example.com") && !is_loopback("db"));
        assert!(is_private_host("db") && !is_private_host("db.example.com"));
    }

    #[test]
    fn values_over_several_lines_hold_no_variables() {
        let text = "KEY=\"-----BEGIN\nMIIEabc=\n# no comment\n-----END\"\n\
                    FLAG=\"a\" # set to \"b\"\nNEXT=1\n";
        let schema = parse(text);
        assert_eq!(schema.names(), ["KEY", "FLAG", "NEXT"]);
        assert_eq!(item(&schema, "FLAG").example, "a");
        assert_eq!(item(&schema, "NEXT").description, None);
    }

    #[test]
    fn keys_without_quotes_hold_no_variables_and_describe_none() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let key = format!("{begin}\n# MIIE\ndGFpbA==\n{end}");
        let schema = parse(&format!("KEY={key}\nA=\n# {key}\nB=\n{key}\n# Port\nC=\n"));
        assert_eq!(schema.names(), ["KEY", "A", "B", "C"]);
        assert_eq!(item(&schema, "B").description, None);
        assert_eq!(item(&schema, "C").description.as_deref(), Some("Port"));
    }

    #[test]
    fn inline_comments_respect_quotes_and_values() {
        assert_eq!(inline_comment("A=\"x # y\" # @optional"), Some("@optional"));
        assert_eq!(inline_comment("A=#notacomment"), None);
        assert_eq!(inline_comment("A=value"), None);
        assert_eq!(inline_comment("A= # @type=port"), Some("@type=port"));
    }

    #[test]
    fn merges_schema_files() {
        let mut example = parse("# @optional\nA=hello\nB=\n");
        example.merge(parse("# @type=url\nA=\nC=\n"));
        assert_eq!(example.names(), ["A", "B", "C"]);
        let a = item(&example, "A");
        assert_eq!(a.value_type, ValueType::Url);
        assert!(a.required, "the schema file wins");
        assert_eq!(a.example, "hello", "the example value is kept");
    }

    #[test]
    fn validates_types_and_patterns() {
        let schema = parse(EXAMPLE);
        let port = item(&schema, "PORT");
        assert_eq!(port.validate(""), Ok(()));
        assert_eq!(port.validate("8080"), Ok(()));
        assert!(port.validate("0").is_err());
        assert!(port.validate("70000").is_err());
        let database = item(&schema, "DATABASE_URL");
        assert_eq!(database.validate(""), Err("a value is required".to_owned()));
        assert_eq!(database.validate("postgres://localhost/app"), Ok(()));
        assert!(database.validate("not a url").is_ok(), "type is string");
        let stripe = item(&schema, "STRIPE_SECRET_KEY");
        assert_eq!(stripe.validate("sk_test_abc123"), Ok(()));
        let error = stripe.validate("pk_test_abc").unwrap_err();
        assert!(error.starts_with("must match"));
        assert!(!error.contains("pk_test_abc"));
    }

    #[test]
    fn checks_every_type() {
        let cases = [
            (ValueType::Url, "https://example.com/x", "example.com"),
            (ValueType::Email, "dev@example.com", "dev@localhost"),
            (ValueType::Number, "1.5", "abc"),
            (ValueType::Integer, "-3", "1.5"),
            (ValueType::Boolean, "On", "maybe"),
            (
                ValueType::Uuid,
                "123e4567-e89b-12d3-a456-426614174000",
                "123e4567",
            ),
            (ValueType::Hex, "deadBEEF", "xyz"),
            (ValueType::Base64, "aGVsbG8=", "***"),
            (ValueType::Json, "{\"a\":1}", "{a:1}"),
        ];
        for (value_type, good, bad) in cases {
            assert_eq!(value_type.check(good), Ok(()), "{value_type} {good}");
            assert!(value_type.check(bad).is_err(), "{value_type} {bad}");
            assert_eq!(ValueType::from_name(value_type.as_str()), Some(value_type));
        }
    }

    #[test]
    fn generates_values() {
        assert_eq!(Generate::parse("hex:4"), Some(Generate::Hex(4)));
        assert_eq!(Generate::parse("base64:3"), Some(Generate::Base64(3)));
        assert_eq!(Generate::parse("UUID"), Some(Generate::Uuid));
        assert_eq!(Generate::parse("hex:2000"), None);
        assert_eq!(Generate::parse("words:3"), None);

        let fixed = |bytes: &mut [u8]| bytes.fill(0xab);
        assert_eq!(Generate::Hex(4).generate_with(fixed), "abababab");
        assert_eq!(Generate::Base64(3).generate_with(fixed), "q6ur");
        let uuid = Generate::Uuid.generate_with(fixed);
        assert_eq!(uuid, "abababab-abab-4bab-abab-abababababab");
        assert_eq!(ValueType::Uuid.check(&uuid), Ok(()));

        let random = Generate::Hex(16).generate().unwrap();
        assert_eq!(random.len(), 32);
        assert_ne!(random, Generate::Hex(16).generate().unwrap());
        assert_eq!(Generate::Base64(32).to_string(), "base64:32");
    }

    #[test]
    fn detects_placeholders() {
        for value in ["your-api-key", "changeme", "<token>", "sk_test_xxx", "..."] {
            assert!(is_placeholder(value), "{value}");
        }
        for value in ["3000", "info", "http://localhost:3000"] {
            assert!(!is_placeholder(value), "{value}");
        }
    }
}
