//! Variable expansion: what `URL=http://$HOST:${PORT:-3000}` becomes in the tools that expand.
//!
//! The env file format has no expansion of its own. [`crate::frameworks::Framework::expand`] says
//! which tools do it: dotenv and Node do not, so there the text stays as it is.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::compose::matching_brace;
use crate::parser::Entry;

/// Values stop growing here, so values that repeat each other cannot fill the memory.
const MAX_LENGTH: usize = 256 * 1024;

/// References inside references deeper than this stay as text, so a file cannot use up the stack.
const MAX_DEPTH: usize = 64;

/// The rules of a tool. All of them know `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`,
/// `${VAR:+other}` and `${VAR+other}`, take `\$` as a plain `$`, and leave nothing for a variable
/// that is not set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Syntax {
    /// `dotenv-expand`: Next.js, Vite and what is built on it, Expo, Create React App. Quotes
    /// make no difference, and an empty variable counts as not set.
    DotenvExpand,
    /// Docker Compose: values in single quotes stay as they are, and `$$` is a plain `$`.
    Compose,
}

/// The values of `entries` after expansion, in the same order. References look in the shell
/// first (`shell` returns the value of a variable set there), then in `entries`.
pub fn expand(
    entries: &[&Entry],
    syntax: Syntax,
    shell: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, Zeroizing<String>)> {
    let mut expander = Expander {
        entries: entries
            .iter()
            .map(|entry| (entry.key.as_str(), *entry))
            .collect(),
        done: HashMap::new(),
        depth: 0,
        syntax,
        shell,
    };
    entries
        .iter()
        .map(|entry| (entry.key.clone(), expander.entry(entry)))
        .collect()
}

struct Expander<'a> {
    entries: HashMap<&'a str, &'a Entry>,
    /// Finished values, and `None` for the ones being worked on.
    done: HashMap<&'a str, Option<Zeroizing<String>>>,
    depth: usize,
    syntax: Syntax,
    shell: &'a dyn Fn(&str) -> Option<String>,
}

impl<'a> Expander<'a> {
    fn entry(&mut self, entry: &'a Entry) -> Zeroizing<String> {
        if let Some(Some(value)) = self.done.get(entry.key.as_str()) {
            return value.clone();
        }
        if self.syntax == Syntax::Compose && entry.quote == Some('\'') {
            return entry.value.clone();
        }
        self.done.insert(&entry.key, None);
        let value = self.text(&entry.value);
        self.done.insert(&entry.key, Some(value.clone()));
        value
    }

    fn variable(&mut self, name: &str) -> Option<Zeroizing<String>> {
        if let Some(value) = (self.shell)(name) {
            return Some(Zeroizing::new(value));
        }
        let entry = *self.entries.get(name)?;
        if let Some(None) = self.done.get(name) {
            // The value refers to itself.
            return None;
        }
        Some(self.entry(entry))
    }

    fn text(&mut self, text: &str) -> Zeroizing<String> {
        if self.depth == MAX_DEPTH {
            return Zeroizing::new(text.to_owned());
        }
        self.depth += 1;
        let mut result = Zeroizing::new(String::with_capacity(text.len()));
        let mut rest = text;
        while let Some(at) = rest.find(['$', '\\']) {
            if result.len() > MAX_LENGTH {
                break;
            }
            result.push_str(&rest[..at]);
            rest = &rest[at..];
            if let Some(tail) = rest.strip_prefix("\\$") {
                result.push('$');
                rest = tail;
            } else if let Some((value, tail)) = self.reference(rest) {
                result.push_str(&value);
                rest = tail;
            } else {
                // `$` and `\` are one byte each.
                result.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
        result.push_str(rest);
        self.depth -= 1;
        result
    }

    /// The value of the reference at the start of `text`, and what follows it.
    fn reference<'t>(&mut self, text: &'t str) -> Option<(Zeroizing<String>, &'t str)> {
        let after = text.strip_prefix('$')?;
        if let Some(tail) = after.strip_prefix('$') {
            let is_escape = self.syntax == Syntax::Compose;
            return is_escape.then(|| (Zeroizing::new("$".to_owned()), tail));
        }
        if let Some(body) = after.strip_prefix('{') {
            let close = matching_brace(body)?;
            return Some((self.braces(&body[..close]), &body[close + 1..]));
        }
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let end = after.find(|c: char| !is_name(c)).unwrap_or(after.len());
        if end == 0 || after.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let value = self.variable(&after[..end]).unwrap_or_default();
        Some((value, &after[end..]))
    }

    /// The inside of `${...}`.
    fn braces(&mut self, body: &str) -> Zeroizing<String> {
        let name_end = body.find([':', '-', '+', '?']).unwrap_or(body.len());
        let (name, operation) = body.split_at(name_end);
        let value = self.variable(name);
        let (operator, empty_counts) = match operation.strip_prefix(':') {
            Some(operator) => (operator, false),
            None => (operation, self.syntax == Syntax::Compose),
        };
        let is_set = value
            .as_ref()
            .is_some_and(|value| empty_counts || !value.is_empty());
        if let Some(default) = operator.strip_prefix('-') {
            if !is_set {
                return self.text(default);
            }
        } else if let Some(other) = operator.strip_prefix('+') {
            return if is_set {
                self.text(other)
            } else {
                Zeroizing::default()
            };
        }
        value.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::parser::parse;

    fn expanded(text: &str, syntax: Syntax, shell: &[(&str, &str)]) -> Vec<(String, String)> {
        let document = parse(text);
        let shell = |name: &str| {
            let found = shell.iter().find(|(known, _)| *known == name);
            found.map(|(_, value)| (*value).to_owned())
        };
        expand(&document.unique_entries(), syntax, &shell)
            .into_iter()
            .map(|(name, value)| (name, value.as_str().to_owned()))
            .collect()
    }

    fn last(text: &str, syntax: Syntax) -> String {
        expanded(text, syntax, &[]).pop().unwrap().1
    }

    #[test]
    fn expands_references() {
        let cases = [
            ("HOST=db\nURL=http://$HOST/x", "http://db/x"),
            ("HOST=db\nURL=http://${HOST}s", "http://dbs"),
            ("URL=${HOST:-local}:${PORT-80}", "local:80"),
            ("HOST=db\nURL=${HOST:-local}", "db"),
            ("HOST=db\nURL=${HOST:+yes}${PORT:+no}", "yes"),
            ("B=b\nURL=${A:-${B:-c}}", "b"),
            ("URL=[$NOPE][${NOPE}]", "[][]"),
            ("HOST=db\nURL=\\$HOST", "$HOST"),
            ("URL='cost: $5, 100$'", "cost: $5, 100$"),
            ("URL=C:\\dir", "C:\\dir"),
            ("URL=${open", "${open"),
        ];
        for (text, value) in cases {
            for syntax in [Syntax::DotenvExpand, Syntax::Compose] {
                assert_eq!(last(text, syntax), value, "{text} {syntax:?}");
            }
        }
    }

    #[test]
    fn the_order_of_lines_does_not_matter() {
        let values = expanded("A=$B\nB=$C\nC=1", Syntax::DotenvExpand, &[]);
        assert!(values.iter().all(|(_, value)| value == "1"));
    }

    #[test]
    fn the_shell_wins() {
        let text = "HOST=file\nURL=$HOST";
        let values = expanded(text, Syntax::DotenvExpand, &[("HOST", "$shell")]);
        assert_eq!(values[1].1, "$shell");
    }

    #[test]
    fn tools_disagree_on_some_details() {
        let (next, compose) = (Syntax::DotenvExpand, Syntax::Compose);
        let single = "HOST=db\nURL='$HOST'";
        assert_eq!(last(single, next), "db");
        assert_eq!(last(single, compose), "$HOST");
        assert_eq!(last("P=pa$$word", next), "pa$");
        assert_eq!(last("P=pa$$word", compose), "pa$word");
        assert_eq!(last("E=\nP=${E-x}", next), "x");
        assert_eq!(last("E=\nP=${E-x}", compose), "");
    }

    #[test]
    fn values_that_refer_to_themselves_end() {
        assert_eq!(last("A=x$A", Syntax::DotenvExpand), "x");
        assert_eq!(last("A=1$B\nB=2$A", Syntax::DotenvExpand), "2");
        let mut text = "V0=0123456789\n".to_owned();
        for index in 1..40 {
            let before = index - 1;
            let _ = writeln!(text, "V{index}=$V{before}$V{before}");
        }
        assert!(last(&text, Syntax::Compose).len() < 8 * MAX_LENGTH);
    }

    #[test]
    fn long_chains_do_not_use_up_the_stack() {
        let mut text = String::new();
        for index in 0..50_000 {
            let _ = writeln!(text, "V{index}=$V{}", index + 1);
        }
        assert_eq!(expanded(&text, Syntax::DotenvExpand, &[]).len(), 50_000);
        let nested = format!("A={}1{}", "${B:-".repeat(5_000), "}".repeat(5_000));
        assert!(last(&nested, Syntax::DotenvExpand).starts_with("${B:-"));
    }
}
