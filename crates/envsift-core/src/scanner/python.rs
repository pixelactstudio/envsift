//! Env reads in Python, also through pydantic settings classes.

use std::collections::{HashMap, HashSet};

use super::UsageContext::Server;
use super::extract::{Group, Hit, apply, first_capture, is_upper_name, patterns};
use crate::comments::{Syntax, blank_literals};
use crate::text::{indent, lines_with_offsets};

/// Every variable mentioned in `text`, which has no comments anymore.
pub(super) fn python(text: &str, hits: &mut Vec<Hit>) {
    apply(Group::Python, text, hits);
    // Without the import it is an argument that a web server fills in.
    if text.contains("from os import") {
        apply(Group::PythonEnviron, text, hits);
    }
    if text.contains("decouple") {
        apply(Group::Decouple, text, hits);
    }
    aliases(text, hits);
    if text.contains("BaseSettings") {
        settings(text, hits);
    }
}

/// Reads through a variable: `env = os.environ`, then `env["NAME"]`.
fn aliases(text: &str, hits: &mut Vec<Hit>) {
    let mut names = Vec::new();
    apply(Group::PythonAlias, text, &mut names);
    let names: HashSet<String> = names.into_iter().map(|hit| hit.name).collect();
    let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.');
    for name in &names {
        for (at, _) in text.match_indices(name.as_str()) {
            let after = at + name.len();
            if text[..at].ends_with(is_part) {
                continue;
            }
            let read = first_capture(Group::PythonRead, &text[after..]);
            if let Some((variable, offset)) = read.filter(|(name, _)| is_upper_name(name)) {
                hits.push(Hit::new(variable, after + offset, Server));
            }
        }
    }
}

/// Fields of the classes that inherit from pydantic's `BaseSettings`, also through another class
/// in the same file.
fn settings(text: &str, hits: &mut Vec<Hit>) {
    // Without what is inside strings, so that docstrings do not look like fields.
    let skeleton = blank_literals(text, Syntax::Hash);
    let lines = lines_with_offsets(&skeleton);
    // Classes with settings, and the prefix their fields get.
    let mut classes = HashMap::from([("BaseSettings", "")]);
    let mut index = 0;
    while index < lines.len() {
        let (_, line) = lines[index];
        index += 1;
        let mut found = patterns(Group::PydanticClass);
        let parts = found.find_map(|compiled| {
            let found = compiled.regex.captures(line)?;
            Some((found.get(1)?.as_str(), found.get(2)?.as_str()))
        });
        let Some((class, bases)) = parts else {
            continue;
        };
        let mut bases = bases
            .split(',')
            .filter_map(|base| base.trim().rsplit('.').next());
        let Some(inherited) = bases.find_map(|base| classes.get(base).copied()) else {
            continue;
        };
        let level = indent(line);
        let length = lines[index..]
            .iter()
            .take_while(|(_, line)| line.trim().is_empty() || indent(line) > level)
            .count();
        let prefix = fields(text, &lines[index..index + length], inherited, hits);
        classes.insert(class, prefix);
        index += length;
    }
}

/// Adds the fields of one class and returns the prefix of their variables.
fn fields<'a>(
    text: &'a str,
    body: &[(usize, &str)],
    inherited: &'a str,
    hits: &mut Vec<Hit>,
) -> &'a str {
    let (Some((start, _)), Some((last, line))) = (body.first(), body.last()) else {
        return inherited;
    };
    let end = last + line.len();
    let prefix = first_capture(Group::EnvPrefix, &text[*start..end]);
    let prefix = prefix.map_or(inherited, |(prefix, _)| prefix);
    let level = body
        .iter()
        .find(|(_, line)| !line.trim().is_empty())
        .map_or(0, |(_, line)| indent(line));
    // Lines that start a statement of the class, not `)` and what is indented more.
    let starts = |line: &str| {
        let content = line.trim_start();
        indent(line) == level && !content.is_empty() && !content.starts_with([')', ']', '}'])
    };
    let mut statements = body.iter().filter(|(_, line)| starts(line)).peekable();
    while let Some(&(offset, line)) = statements.next() {
        let content = line.trim_start();
        let Some((field, _)) = first_capture(Group::PydanticField, content) else {
            continue;
        };
        if field.starts_with('_') || field.starts_with("model_") || content.contains("ClassVar") {
            continue;
        }
        let end = statements.peek().map_or(end, |(next, _)| *next);
        let statement = &text[offset..end];
        if let Some((alias, at)) = first_capture(Group::Alias, statement) {
            let mut names = Vec::new();
            apply(Group::Quoted, alias, &mut names);
            hits.extend(names.into_iter().map(|hit| Hit {
                offset: offset + at + hit.offset,
                name: hit.name.to_ascii_uppercase(),
                ..hit
            }));
        } else {
            let name = format!("{prefix}{field}").to_ascii_uppercase();
            hits.push(Hit::new(&name, offset + level, Server));
        }
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<String> {
        let mut hits = Vec::new();
        python(text, &mut hits);
        hits.sort_by_key(|hit| hit.offset);
        hits.into_iter().map(|hit| hit.name).collect()
    }

    #[test]
    fn finds_reads() {
        let cases = [
            ("os.environ[\"A\"]", "A"),
            ("os.environ.get(\n    'A', 'x'\n)", "A"),
            ("if 'A' not in os.environ:", "A"),
            ("from os import getenv\ngetenv('A')", "A"),
            (
                "from os import environ\nenviron['A']; 'B' in environ; (environ.get('C'))",
                "A B C",
            ),
            (
                "env = os.environ\nenv['A']; env.get('B'); env.get('lower')",
                "A B",
            ),
            ("env.bool('A', default=False); env('B')", "A B"),
            ("from decouple import config\nconfig('A', cast=int)", "A"),
        ];
        for (text, expected) in cases {
            let expected: Vec<&str> = expected.split_whitespace().collect();
            assert_eq!(names(text), expected, "{text}");
        }
        let nothing = [
            "env = tool.get('env') or {}\nenv.get('SECRET_REFS')",
            "config('A')",
            "env = os.environ.copy()\nenv['A'] = '1'",
            "request.environ['REMOTE_ADDR']; request.environ.get('HTTP_HOST')",
            "from os import path\nrequest.environ['REMOTE_ADDR']",
            "def app(environ, start):\n    'A' in environ or environ['PATH_INFO']",
        ];
        for text in nothing {
            assert_eq!(names(text), [] as [&str; 0], "{text}");
        }
    }

    #[test]
    fn finds_settings() {
        let text = r#"
class Base(BaseSettings):
    """
    Settings.
    https://example.test/docs
    """

    model_config = SettingsConfigDict(env_prefix="APP_")
    kinds: ClassVar[set[str]] = set()
    host: str = Field(
        description="Where: it runs",
        default="x",
    )
    inner: str = Field(
        validation_alias=AliasChoices("OLD_KEY", "new_key"),
    )

    def port(self) -> int:
        local: int = 1
        return local

class Child(Base):
    _private: int = 1
    token: str = Field(alias="TOKEN")
    port: int = 1

class Other(BaseModel):
    nothing: str
"#;
        assert_eq!(
            names(text),
            ["APP_HOST", "OLD_KEY", "NEW_KEY", "TOKEN", "APP_PORT"]
        );
    }
}
