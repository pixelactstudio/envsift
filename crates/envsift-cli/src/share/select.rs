//! Choosing variables by name with `--only` and `--except`.

use clap::Args;
use envsift_core::parser::{parse, raw_lines};
use envsift_core::suggest::suggestions;
use zeroize::Zeroizing;

use crate::error::CliError;

/// Most names in an error about a name that does not exist.
const MAX_NAMES: usize = 12;

/// The flags that choose variables.
#[derive(Debug, Clone, Default, Args)]
pub struct Selection {
    /// Only these variables. `*` matches any text (`STRIPE_*`).
    #[arg(long, value_name = "NAME", value_delimiter = ',')]
    pub only: Vec<String>,

    /// All variables but these. `*` matches any text.
    #[arg(long, value_name = "NAME", value_delimiter = ',')]
    pub except: Vec<String>,
}

impl Selection {
    /// Whether neither flag was given.
    pub fn is_empty(&self) -> bool {
        self.only.is_empty() && self.except.is_empty()
    }

    /// The names in `names` that the flags leave. Fails for one that is not there.
    pub fn pick(&self, names: &[String]) -> Result<Vec<String>, CliError> {
        for patterns in [&self.only, &self.except] {
            check(patterns, names.iter().map(String::as_str))?;
        }
        let is_in = |patterns: &[String], name: &str| {
            let mut patterns = patterns.iter();
            patterns.any(|pattern| matches(pattern, name))
        };
        let picked: Vec<String> = names
            .iter()
            .filter(|name| self.only.is_empty() || is_in(&self.only, name))
            .filter(|name| !is_in(&self.except, name))
            .cloned()
            .collect();
        if picked.is_empty() {
            return Err(CliError::Usage(
                "`--only` and `--except` leave no variable".into(),
            ));
        }
        Ok(picked)
    }
}

/// Fails for a pattern that fits none of the names.
pub fn check<'a>(
    patterns: &[String],
    names: impl Iterator<Item = &'a str> + Clone,
) -> Result<(), CliError> {
    let Some(unknown) = patterns
        .iter()
        .find(|pattern| !names.clone().any(|name| matches(pattern, name)))
    else {
        return Ok(());
    };
    let error = CliError::Usage(format!("there is no variable {unknown}"));
    let close = suggestions(unknown, names.clone(), 3);
    if !close.is_empty() {
        return Err(error.next_step(format!("did you mean `{}`?", close.join("` or `"))));
    }
    let known: Vec<&str> = names.clone().take(MAX_NAMES).collect();
    let more = names.count().saturating_sub(MAX_NAMES);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    Err(error.next_step(format!("there are {}{more}", known.join(", "))))
}

/// Whether `name` matches a pattern where `*` stands for any text.
pub fn matches(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut tail) = name.strip_prefix(start) else {
        return false;
    };
    let mut parts = rest.split('*').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return tail.ends_with(part);
        }
        match tail.split_once(part) {
            Some((_, after)) => tail = after,
            None => return false,
        }
    }
    true
}

/// The assignments of `names` in an env file as they are written there, without the comments
/// around them. When a name is set twice, the last one counts.
pub fn assignments(text: &str, names: &[String]) -> Zeroizing<String> {
    let document = parse(text);
    let lines = raw_lines(text);
    let mut picked = Zeroizing::new(String::with_capacity(text.len()));
    for entry in &document.entries {
        let is_last = document
            .get(&entry.key)
            .is_some_and(|last| last.line == entry.line);
        if !is_last || !names.contains(&entry.key) {
            continue;
        }
        let last = entry.last_line - 1;
        for line in &lines[entry.line - 1..last] {
            picked.push_str(line);
        }
        picked.push_str(&lines[last][..entry.value_end]);
        picked.push('\n');
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(only: &[&str], except: &[&str]) -> Selection {
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Selection {
            only: owned(only),
            except: owned(except),
        }
    }

    #[test]
    fn picks_by_name_and_pattern() {
        let names = ["STRIPE_KEY", "STRIPE_HOOK", "PORT"].map(str::to_owned);
        let pick = |only: &[&str], except: &[&str]| selection(only, except).pick(&names).unwrap();
        assert_eq!(pick(&[], &[]), names);
        assert_eq!(pick(&["STRIPE_*"], &["*_HOOK"]), ["STRIPE_KEY"]);
        assert_eq!(pick(&[], &["STRIPE_*"]), ["PORT"]);

        let error = |only: &[&str], except: &[&str]| {
            let error = selection(only, except).pick(&names).unwrap_err();
            format!("{error}: {}", error.advice().next.unwrap_or_default())
        };
        assert!(error(&["STRIPE_KEI"], &[]).contains("did you mean `STRIPE_KEY`"));
        assert!(error(&[], &["NOPE_*"]).contains("STRIPE_KEY, STRIPE_HOOK, PORT"));
        assert!(error(&["PORT"], &["*"]).contains("leave no variable"));
    }

    #[test]
    fn matches_patterns() {
        assert!(matches("STRIPE_*", "STRIPE_KEY"));
        assert!(matches("*_URL", "API_URL") && matches("*", "A"));
        assert!(matches("NEXT_*_KEY", "NEXT_PUBLIC_KEY"));
        assert!(!matches("STRIPE", "STRIPE_KEY") && !matches("*_URL", "URL_A"));
    }

    #[test]
    fn takes_assignments_as_they_are_written() {
        let text = "# OLD=1\nA=1\nexport B=\"${A} x\" # why\nC='one\ntwo' # two\r\nA=3\nD=4";
        let names = ["A", "B", "C"].map(str::to_owned);
        assert_eq!(
            assignments(text, &names).as_str(),
            "export B=\"${A} x\"\nC='one\ntwo'\nA=3\n"
        );
    }

    #[test]
    fn takes_a_key_without_quotes_as_a_whole() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let key = format!("KEY={begin}\r\nMIIE\r\ndGFpbA==\r\n{end}");
        let text = format!("A=1\r\n{key} # May\r\nB=2\r\n");
        let picked = assignments(&text, &["KEY".to_owned()]);
        assert_eq!(*picked, key + "\n");
    }
}
