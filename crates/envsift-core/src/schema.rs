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
//! Supported decorators: `@required`, `@optional`, `@sensitive`, `@type=<type>`,
//! `@docs <url>`, `@pattern <regex>` (takes the rest of the line), `@generate hex:N|base64:N|uuid`
//! and `@from compose:<service>`. A comment block that ends with `# ---` before the first variable
//! is the header; it may set `@defaultRequired` and `@defaultSensitive`.
//!
//! Everything here is pure: parsing never touches the file system, and [`Generate::generate_with`]
//! takes its random bytes from the caller.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use regex::Regex;
use serde::Serialize;

use crate::parser;
use crate::rules::{known_var, rules};
use crate::text::is_env_name;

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
    /// Whether a value is needed.
    pub required: bool,
    /// Whether the value is a secret (hidden input, never shown).
    pub sensitive: bool,
    /// Kind of value.
    #[serde(rename = "type")]
    pub value_type: ValueType,
    /// Where to get a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
    /// Regular expression the whole value must match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// How to generate a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generate: Option<Generate>,
    /// Compose service that provides the value (`@from compose:<service>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_compose: Option<String>,
}

impl SchemaItem {
    /// The value in the file when it is a usable default: not empty, not a secret and not a
    /// placeholder such as `your-api-key` or `changeme`.
    pub fn default_value(&self) -> Option<&str> {
        let value = self.example.trim();
        if value.is_empty() || self.sensitive || is_placeholder(value) {
            return None;
        }
        Some(value)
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
    /// with the same name, keeping this file's example value when `other` has none.
    pub fn merge(&mut self, other: Schema) {
        for mut item in other.items {
            match self.items.iter_mut().find(|known| known.name == item.name) {
                Some(known) => {
                    if item.example.is_empty() {
                        item.example = std::mem::take(&mut known.example);
                    }
                    *known = item;
                }
                None => self.items.push(item),
            }
        }
        self.warnings.extend(other.warnings);
    }
}

/// Decorators collected for one variable.
#[derive(Debug, Default)]
struct Decorators {
    required: Option<bool>,
    sensitive: Option<bool>,
    value_type: Option<ValueType>,
    docs: Option<String>,
    pattern: Option<String>,
    generate: Option<Generate>,
    from_compose: Option<String>,
}

/// File-wide defaults from the header.
#[derive(Debug, Clone, Copy)]
struct Defaults {
    required: bool,
    sensitive: Option<bool>,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            required: true,
            sensitive: None,
        }
    }
}

/// Parses an example or schema file.
pub fn parse(text: &str) -> Schema {
    let document = parser::parse(text);
    let mut schema = Schema::default();
    let mut defaults = Defaults::default();
    let mut comments: Vec<(usize, String)> = Vec::new();
    let mut seen_item = false;

    for (index, raw) in text.lines().enumerate() {
        let line_number = index + 1;
        let line = raw.trim();
        if line.is_empty() {
            comments.clear();
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            let comment = comment.trim();
            if comment.starts_with("---") && !seen_item {
                defaults = header_defaults(&comments, &mut schema.warnings);
                comments.clear();
            } else {
                comments.push((line_number, comment.to_owned()));
            }
            continue;
        }
        let Some(name) = assignment_name(line) else {
            comments.clear();
            continue;
        };
        seen_item = true;
        let example = if only_comment_after_equals(line) {
            String::new()
        } else {
            document
                .entries
                .iter()
                .find(|entry| entry.line == line_number && entry.key == name)
                .map_or_else(String::new, |entry| entry.value.clone())
        };
        let mut decorators = Decorators::default();
        let mut description: Vec<&str> = Vec::new();
        for (comment_line, comment) in &comments {
            if comment.starts_with('@') {
                read_decorators(
                    comment,
                    *comment_line,
                    &mut decorators,
                    &mut schema.warnings,
                );
            } else if !comment.is_empty() {
                description.push(comment);
            }
        }
        if let Some(inline) = inline_comment(line) {
            if inline.starts_with('@') {
                read_decorators(inline, line_number, &mut decorators, &mut schema.warnings);
            }
        }
        let item = build_item(
            name,
            line_number,
            example,
            &description,
            decorators,
            defaults,
        );
        schema.items.retain(|known| known.name != item.name);
        schema.items.push(item);
        comments.clear();
    }
    schema
}

fn build_item(
    name: &str,
    line: usize,
    example: String,
    description: &[&str],
    decorators: Decorators,
    defaults: Defaults,
) -> SchemaItem {
    let known = known_var(name);
    let sensitive = decorators
        .sensitive
        .or(defaults.sensitive)
        .unwrap_or_else(|| {
            known.is_some_and(|known| known.sensitive) || rules().is_secret_name(name)
        });
    let description = (!description.is_empty()).then(|| description.join(" "));
    SchemaItem {
        name: name.to_owned(),
        line,
        example,
        description,
        required: decorators.required.unwrap_or(defaults.required),
        sensitive,
        value_type: decorators.value_type.unwrap_or_default(),
        docs: decorators.docs,
        pattern: decorators.pattern,
        generate: decorators.generate,
        from_compose: decorators.from_compose,
    }
}

/// `KEY` from `KEY=value` or `export KEY=value`.
fn assignment_name(line: &str) -> Option<&str> {
    let line = line.strip_prefix("export ").map_or(line, str::trim_start);
    let (name, _) = line.split_once('=')?;
    let name = name.trim();
    is_env_name(name).then_some(name)
}

/// `KEY= # comment`: no value, only a comment (the dotenv parser would keep `# comment`).
fn only_comment_after_equals(line: &str) -> bool {
    line.split_once('=')
        .is_some_and(|(_, raw)| raw.starts_with([' ', '\t']) && raw.trim_start().starts_with('#'))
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

fn header_defaults(comments: &[(usize, String)], warnings: &mut Vec<SchemaWarning>) -> Defaults {
    let mut defaults = Defaults::default();
    for (line, comment) in comments {
        for (name, argument) in split_decorators(comment) {
            match name {
                "defaultRequired" => match parse_flag(argument) {
                    Some(flag) => defaults.required = flag,
                    None => warn(warnings, *line, "@defaultRequired expects true or false"),
                },
                "defaultSensitive" => match parse_flag(argument) {
                    Some(flag) => defaults.sensitive = Some(flag),
                    None => warn(warnings, *line, "@defaultSensitive expects true or false"),
                },
                _ => {}
            }
        }
    }
    defaults
}

fn read_decorators(
    comment: &str,
    line: usize,
    decorators: &mut Decorators,
    warnings: &mut Vec<SchemaWarning>,
) {
    for (name, argument) in split_decorators(comment) {
        match name {
            "required" => match parse_flag(argument) {
                Some(flag) => decorators.required = Some(flag),
                None => warn(warnings, line, "@required expects true or false"),
            },
            "optional" => match parse_flag(argument) {
                Some(flag) => decorators.required = Some(!flag),
                None => warn(warnings, line, "@optional expects true or false"),
            },
            "sensitive" => match parse_flag(argument) {
                Some(flag) => decorators.sensitive = Some(flag),
                None => warn(warnings, line, "@sensitive expects true or false"),
            },
            "type" => match argument.and_then(ValueType::from_name) {
                Some(value_type) => decorators.value_type = Some(value_type),
                None => warn(
                    warnings,
                    line,
                    &format!("unknown @type `{}`", argument.unwrap_or_default()),
                ),
            },
            "docs" => match argument.filter(|url| !url.is_empty()) {
                Some(url) => decorators.docs = Some(url.to_owned()),
                None => warn(warnings, line, "@docs needs a URL"),
            },
            "pattern" => match argument.map(strip_slashes) {
                Some(pattern) if full_match_regex(pattern).is_some() => {
                    decorators.pattern = Some(pattern.to_owned());
                }
                _ => warn(warnings, line, "@pattern needs a valid regular expression"),
            },
            "generate" => match argument.and_then(Generate::parse) {
                Some(generate) => decorators.generate = Some(generate),
                None => warn(
                    warnings,
                    line,
                    "@generate expects hex:N, base64:N or uuid (N from 1 to 1024)",
                ),
            },
            "from" => match argument.and_then(|source| source.strip_prefix("compose:")) {
                Some(service) if !service.trim().is_empty() => {
                    decorators.from_compose = Some(service.trim().to_owned());
                }
                _ => warn(warnings, line, "@from expects compose:<service>"),
            },
            other => warn(warnings, line, &format!("unknown decorator @{other}")),
        }
    }
}

fn warn(warnings: &mut Vec<SchemaWarning>, line: usize, message: &str) {
    warnings.push(SchemaWarning {
        line,
        message: message.to_owned(),
    });
}

/// Decorators that take a value after a space (`@docs https://...`).
const SPACED_ARGUMENTS: &[&str] = &["type", "docs", "pattern", "generate", "from"];

/// Splits a comment into `(name, argument)` pairs. Arguments use `=value`, `(value)` or, for
/// decorators in [`SPACED_ARGUMENTS`], ` value`. `@pattern` takes the rest of the line.
fn split_decorators(comment: &str) -> Vec<(&str, Option<&str>)> {
    let mut found = Vec::new();
    let mut rest = comment.trim();
    while let Some(at) = rest.find('@') {
        let before_ok = at == 0 || rest[..at].ends_with([' ', '\t']);
        let after = &rest[at + 1..];
        if !before_ok {
            rest = after;
            continue;
        }
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(after.len());
        let name = &after[..name_len];
        let tail = &after[name_len..];
        if name.is_empty() {
            rest = tail;
            continue;
        }
        let (argument, next) = decorator_argument(name, tail);
        found.push((name, argument));
        rest = next;
    }
    found
}

/// The argument of decorator `name` at the start of `tail`, and the text after it.
fn decorator_argument<'a>(name: &str, tail: &'a str) -> (Option<&'a str>, &'a str) {
    if name == "pattern" {
        let argument = tail.strip_prefix('=').unwrap_or(tail).trim();
        return ((!argument.is_empty()).then_some(argument), "");
    }
    if let Some(value) = tail.strip_prefix('=') {
        let end = value.find([' ', '\t']).unwrap_or(value.len());
        return (Some(value[..end].trim()), &value[end..]);
    }
    if let Some(value) = tail.strip_prefix('(') {
        if let Some(close) = value.find(')') {
            return (Some(value[..close].trim()), &value[close + 1..]);
        }
    }
    let starts_with_space = tail.starts_with([' ', '\t']);
    let trimmed = tail.trim_start();
    if starts_with_space && SPACED_ARGUMENTS.contains(&name) && !trimmed.starts_with('@') {
        let end = trimmed.find([' ', '\t']).unwrap_or(trimmed.len());
        if end > 0 {
            return (Some(&trimmed[..end]), &trimmed[end..]);
        }
    }
    (None, tail)
}

/// `None` (bare decorator) means true.
fn parse_flag(argument: Option<&str>) -> Option<bool> {
    match argument.map(str::to_ascii_lowercase).as_deref() {
        None | Some("" | "true" | "yes" | "1") => Some(true),
        Some("false" | "no" | "0") => Some(false),
        Some(_) => None,
    }
}

fn strip_slashes(pattern: &str) -> &str {
    pattern
        .strip_prefix('/')
        .and_then(|inner| inner.strip_suffix('/'))
        .filter(|inner| !inner.is_empty())
        .unwrap_or(pattern)
}

fn full_match_regex(pattern: &str) -> Option<Regex> {
    Regex::new(&format!("^(?:{pattern})$")).ok()
}

/// Words that mark a value in an example file as a placeholder.
const PLACEHOLDER_WORDS: &[&str] = &[
    "your",
    "change",
    "replace",
    "xxx",
    "todo",
    "fixme",
    "example",
    "placeholder",
    "<",
    "...",
];

/// Whether a value from an example file is a placeholder rather than a usable default.
pub fn is_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    PLACEHOLDER_WORDS.iter().any(|word| lower.contains(word)) || rules().is_weak_value(value)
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
    }

    #[test]
    fn warns_about_bad_decorators() {
        let text = "# @type=colour @generate hex:0 @from docker:db @frobnicate\nA=\n";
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
                "unknown decorator @frobnicate",
            ]
        );
        assert!(schema.warnings.iter().all(|warning| warning.line == 1));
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
