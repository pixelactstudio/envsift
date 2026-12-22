//! Decorators in comments: `@required`, `@type=port`, `@docs(https://...)`.
//!
//! Reads envsift's own decorators and the documented parts of the env-spec format that
//! Varlock's `.env.schema` files use. Other tags (`@see`, `@internal`, a mention of `@someone`)
//! are left alone; only a likely misspelling of a decorator gives a warning.

use super::comments::find_link;
use super::{Comment, Generate, SchemaWarning, ValueType, full_match_regex};
use crate::suggest::levenshtein;

/// Every decorator envsift acts on.
const KNOWN: &[&str] = &[
    "docs",
    "docsUrl",
    "from",
    "generate",
    "optional",
    "pattern",
    "public",
    "required",
    "sensitive",
    "type",
];

/// Decorators that take a value after a space (`@docs https://...`).
const SPACED_ARGUMENTS: &[&str] = &["type", "docs", "pattern", "generate", "from"];

/// env-spec types without a check of their own here; any text is accepted.
const UNCHECKED_TYPES: &[&str] = &[
    "array",
    "domain",
    "duration",
    "enum",
    "if",
    "ip",
    "isoDate",
    "md5",
    "record",
    "semver",
    "simpleObject",
    "timeZone",
];

/// Environments that mean "on a developer's machine" in `forEnv(...)`.
const LOCAL_ENVIRONMENTS: &[&str] = &["dev", "develop", "development", "local"];

/// Decorators collected for one variable.
#[derive(Debug, Default)]
pub(super) struct Decorators {
    /// Whether the variable has any decorator envsift knows.
    pub used: bool,
    pub required: Option<bool>,
    pub sensitive: Option<bool>,
    pub value_type: Option<ValueType>,
    pub choices: Vec<String>,
    pub docs: Option<String>,
    pub pattern: Option<String>,
    pub generate: Option<Generate>,
    pub from_compose: Option<String>,
}

impl Decorators {
    /// Reads the decorators of one comment line.
    pub(super) fn read(&mut self, comment: Comment<'_>, warnings: &mut Vec<SchemaWarning>) {
        for (name, argument) in split_decorators(comment.text) {
            if KNOWN.contains(&name) {
                self.used = true;
                if let Err(message) = self.apply(name, argument) {
                    warn(warnings, comment.line, &message);
                }
            } else if let Some(known) = misspelled(name) {
                let message = format!("unknown decorator @{name}; did you mean @{known}?");
                warn(warnings, comment.line, &message);
            }
        }
    }

    fn apply(&mut self, name: &str, argument: Option<&str>) -> Result<(), String> {
        match name {
            "required" => self.required = Some(required_flag(name, argument)?),
            "optional" => self.required = Some(!required_flag(name, argument)?),
            "sensitive" => self.sensitive = Some(sensitive_flag(name, argument)?),
            "public" => self.sensitive = Some(!sensitive_flag(name, argument)?),
            "type" => self.read_type(argument)?,
            "docs" | "docsUrl" => {
                let link = argument.and_then(find_link).or(argument);
                let link = link
                    .filter(|url| !url.is_empty())
                    .ok_or("@docs needs a URL")?;
                self.docs.get_or_insert_with(|| link.to_owned());
            }
            "pattern" => {
                let pattern = argument
                    .map(strip_slashes)
                    .filter(|pattern| full_match_regex(pattern).is_some())
                    .ok_or("@pattern needs a valid regular expression")?;
                self.pattern = Some(pattern.to_owned());
            }
            "generate" => {
                let generate = argument
                    .and_then(Generate::parse)
                    .ok_or("@generate expects hex:N, base64:N or uuid (N from 1 to 1024)")?;
                self.generate = Some(generate);
            }
            _ => {
                let service = argument
                    .and_then(|source| source.strip_prefix("compose:"))
                    .map(str::trim)
                    .filter(|service| !service.is_empty())
                    .ok_or("@from expects compose:<service>")?;
                self.from_compose = Some(service.to_owned());
            }
        }
        Ok(())
    }

    /// `port`, `enum(a, b)` or `string(startsWith=sk_)`.
    fn read_type(&mut self, argument: Option<&str>) -> Result<(), String> {
        let argument = argument.unwrap_or_default();
        let (name, options) = call(argument);
        let options = options.map(split_arguments).unwrap_or_default();
        let known = ValueType::from_name(name);
        if known.is_none() && !UNCHECKED_TYPES.contains(&name) {
            return Err(format!("unknown @type `{argument}`"));
        }
        // `prependHttps` accepts a bare host, which is not a URL yet.
        let bare_host = options.contains(&"prependHttps=true");
        self.value_type = known.filter(|_| !bare_host).or(Some(ValueType::String));
        match name {
            "enum" => self.choices = options.into_iter().map(str::to_owned).collect(),
            "string" => self.pattern = self.pattern.take().or_else(|| string_pattern(&options)),
            _ => {}
        }
        Ok(())
    }
}

/// `@defaultRequired` in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequiredDefault {
    Always(bool),
    /// Variables with a value in the file are required, blank ones are optional.
    Infer,
}

/// `@defaultSensitive` in the header.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SensitiveDefault {
    Always(bool),
    /// Everything except names with this prefix.
    ExceptPrefix(String),
}

/// File-wide defaults from the header.
#[derive(Debug, Default)]
pub(super) struct Defaults {
    required: Option<RequiredDefault>,
    sensitive: Option<SensitiveDefault>,
}

impl Defaults {
    /// Reads `@defaultRequired` and `@defaultSensitive` from the comments before the first
    /// variable.
    pub(super) fn read(&mut self, header: &[Comment<'_>], warnings: &mut Vec<SchemaWarning>) {
        for comment in header {
            for (name, argument) in split_decorators(comment.text) {
                match name {
                    "defaultRequired" if argument == Some("infer") => {
                        self.required = Some(RequiredDefault::Infer);
                    }
                    "defaultRequired" => match flag(argument) {
                        Some(value) => self.required = Some(RequiredDefault::Always(value)),
                        None => warn(
                            warnings,
                            comment.line,
                            "@defaultRequired expects true, false or infer",
                        ),
                    },
                    "defaultSensitive" => match sensitive_default(argument) {
                        Some(value) => self.sensitive = Some(value),
                        None => warn(
                            warnings,
                            comment.line,
                            "@defaultSensitive expects true, false or inferFromPrefix(PREFIX)",
                        ),
                    },
                    _ => {}
                }
            }
        }
    }

    /// Whether the header sets any default.
    pub(super) fn is_set(&self) -> bool {
        self.required.is_some() || self.sensitive.is_some()
    }

    /// The header's answer for a variable with this example value.
    pub(super) fn required(&self, example: &str) -> Option<bool> {
        self.required.map(|default| match default {
            RequiredDefault::Always(value) => value,
            RequiredDefault::Infer => !example.is_empty(),
        })
    }

    /// The header's answer for a variable with this name.
    pub(super) fn sensitive(&self, name: &str) -> Option<bool> {
        self.sensitive.as_ref().map(|default| match default {
            SensitiveDefault::Always(value) => *value,
            SensitiveDefault::ExceptPrefix(prefix) => !name.starts_with(prefix.as_str()),
        })
    }
}

fn sensitive_default(argument: Option<&str>) -> Option<SensitiveDefault> {
    if let Some(value) = flag(argument) {
        return Some(SensitiveDefault::Always(value));
    }
    match call(argument?) {
        ("inferFromPrefix", Some(prefix)) if !prefix.trim().is_empty() => Some(
            SensitiveDefault::ExceptPrefix(unquote(prefix.trim()).to_owned()),
        ),
        _ => None,
    }
}

fn warn(warnings: &mut Vec<SchemaWarning>, line: usize, message: &str) {
    warnings.push(SchemaWarning {
        line,
        message: message.to_owned(),
    });
}

/// The decorator `name` is probably meant to be.
fn misspelled(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    KNOWN.iter().copied().find(|known| {
        let allowed = (known.len() / 4).clamp(1, 2);
        levenshtein(&lower, &known.to_ascii_lowercase()) <= allowed
    })
}

/// `None` (bare decorator) means true.
fn flag(argument: Option<&str>) -> Option<bool> {
    match argument.map(str::to_ascii_lowercase).as_deref() {
        None | Some("" | "true" | "yes" | "1") => Some(true),
        Some("false" | "no" | "0") => Some(false),
        Some(_) => None,
    }
}

/// A flag, or an env-spec condition. `forEnv(...)` counts when it names a local environment;
/// other conditions depend on values envsift does not evaluate, so they do not require one.
fn required_flag(name: &str, argument: Option<&str>) -> Result<bool, String> {
    if let Some(value) = flag(argument) {
        return Ok(value);
    }
    match call(argument.unwrap_or_default()) {
        ("forEnv", Some(environments)) => Ok(split_arguments(environments)
            .iter()
            .any(|environment| LOCAL_ENVIRONMENTS.contains(environment))),
        (_, Some(_)) => Ok(false),
        _ => Err(format!("@{name} expects true or false")),
    }
}

/// A flag, or env-spec options and conditions, which all mean "treat it as a secret".
fn sensitive_flag(name: &str, argument: Option<&str>) -> Result<bool, String> {
    let argument = argument.unwrap_or_default();
    flag(Some(argument))
        .or_else(|| (argument.starts_with('{') || call(argument).1.is_some()).then_some(true))
        .ok_or_else(|| format!("@{name} expects true or false"))
}

/// Splits `name(options)` into its parts.
fn call(text: &str) -> (&str, Option<&str>) {
    match text.split_once('(') {
        Some((name, rest)) => (name, Some(rest.strip_suffix(')').unwrap_or(rest))),
        None => (text, None),
    }
}

/// Splits `a, "b", c=d` on commas, without quotes around whole arguments.
fn split_arguments(text: &str) -> Vec<&str> {
    text.split(',')
        .map(|argument| unquote(argument.trim()))
        .filter(|argument| !argument.is_empty())
        .collect()
}

/// A pattern for `startsWith`, `endsWith` and the length options of env-spec strings. Prefix and
/// suffix win over the length, because they say more about what is wrong.
fn string_pattern(options: &[&str]) -> Option<String> {
    let option = |name: &str| {
        options.iter().find_map(|option| {
            let (key, value) = option.split_once('=')?;
            (key.trim() == name).then(|| unquote(value.trim()))
        })
    };
    let escaped = |name: &str| option(name).map(regex::escape).unwrap_or_default();
    let (prefix, suffix) = (escaped("startsWith"), escaped("endsWith"));
    if !prefix.is_empty() || !suffix.is_empty() {
        return Some(format!("{prefix}.*{suffix}"));
    }
    let number = |name: &str| option(name).and_then(|value| value.parse::<usize>().ok());
    if let Some(length) = number("isLength") {
        return Some(format!(".{{{length}}}"));
    }
    let (min, max) = (number("minLength"), number("maxLength"));
    if min.is_none() && max.is_none() {
        return None;
    }
    let max = max.map(|max| max.to_string()).unwrap_or_default();
    Some(format!(".{{{},{max}}}", min.unwrap_or_default()))
        .filter(|pattern| full_match_regex(pattern).is_some())
}

/// Splits a comment into `(name, argument)` pairs. Arguments use `=value`, `(value)` or, for
/// decorators in [`SPACED_ARGUMENTS`], ` value`. `@pattern` takes the rest of the line. A `#`
/// after a space starts a comment about the decorators.
fn split_decorators(comment: &str) -> Vec<(&str, Option<&str>)> {
    let mut found = Vec::new();
    let mut rest = comment.trim();
    while let Some(at) = rest.find('@') {
        if rest[..at].contains(" #") {
            break;
        }
        let before_ok = at == 0 || rest[..at].ends_with([' ', '\t']);
        let after = &rest[at + 1..];
        if !before_ok {
            rest = after;
            continue;
        }
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(after.len());
        let (name, tail) = after.split_at(name_len);
        if name.is_empty() {
            rest = tail;
            continue;
        }
        let (argument, next) = decorator_argument(name, tail);
        found.push((name, argument.map(unquote)));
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
        let (value, next) = value.split_at(value_len(value));
        return (Some(value), next);
    }
    if tail.starts_with('(') {
        let (value, next) = tail.split_at(value_len(tail));
        if let Some(inner) = value.strip_prefix('(').and_then(|v| v.strip_suffix(')')) {
            return (Some(inner.trim()), next);
        }
        return (None, tail);
    }
    let starts_with_space = tail.starts_with([' ', '\t']);
    let trimmed = tail.trim_start();
    let has_value = !trimmed.is_empty() && !trimmed.starts_with(['@', '#']);
    if starts_with_space && SPACED_ARGUMENTS.contains(&name) && has_value {
        let (value, next) = trimmed.split_at(value_len(trimmed));
        return (Some(value), next);
    }
    (None, tail)
}

/// Length of a decorator value: up to the first space outside brackets and quotes.
fn value_len(text: &str) -> usize {
    let mut depth = 0_usize;
    let mut quote = None;
    for (at, c) in text.char_indices() {
        if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' if at == 0 || depth > 0 => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 && c.is_whitespace() => return at,
            _ => {}
        }
    }
    text.len()
}

fn unquote(text: &str) -> &str {
    ['"', '\'', '`']
        .iter()
        .find_map(|quote| text.strip_prefix(*quote)?.strip_suffix(*quote))
        .unwrap_or(text)
}

fn strip_slashes(pattern: &str) -> &str {
    pattern
        .strip_prefix('/')
        .and_then(|inner| inner.strip_suffix('/'))
        .filter(|inner| !inner.is_empty())
        .unwrap_or(pattern)
}
