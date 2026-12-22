//! The changes `fix` makes to a file, as text in and text out, and what they look like to people.

use envsift_core::parser::{parse, raw_lines};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::lists;

/// More pairs of lines than this are not compared one by one. No file people write gets there.
const MAX_PAIRS: usize = 16_000_000;

/// Stands for a value.
const HIDDEN: &str = "…";

/// One change to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Adds names without a value to a template, each with the comment that explains it.
    Document(Vec<(String, Option<String>)>),
    /// Adds files to a `.gitignore`.
    Ignore(Vec<String>),
    /// Adds names to a list in `turbo.json`.
    List(lists::Place, Vec<String>),
    /// Gives a variable another name and keeps its value.
    Rename(String, String),
    /// Removes names from a template.
    Remove(Vec<String>),
}

impl Edit {
    /// The file with this change. `None` when the change does not fit it any more.
    pub fn apply(&self, text: &str) -> Option<String> {
        match self {
            Self::Document(names) => Some(document(text, names)),
            Self::Ignore(paths) => Some(ignore(text, paths)),
            Self::List(place, names) => lists::add(text, place, names),
            Self::Rename(name, meant) => rename(text, name, meant),
            Self::Remove(names) => Some(remove(text, names)),
        }
    }

    /// Whether the file can hold values, which must not be shown.
    fn is_about_env_files(&self) -> bool {
        !matches!(self, Self::Ignore(_) | Self::List(..))
    }

    /// What the change does to `text`, line by line.
    pub fn diff(&self, text: &str) -> Option<Diff> {
        let changed = self.apply(text)?;
        Some(diff(text, &changed, self.is_about_env_files()))
    }
}

/// One line that goes, comes or changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// 1-based line, in the old file when there is a `before`, else in the new one.
    pub line: usize,
    /// The line that goes. A value in it shows as `…`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// The line that comes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// Which lines a change is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// The lines, without values.
    pub changes: Vec<Change>,
    /// Hash of the real lines, to know later whether they are still the same.
    pub seen: [u8; 32],
}

fn newline_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// `text` with a line break at its end, unless it is empty.
fn closed(text: &str) -> String {
    let mut text = text.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(newline_of(&text));
    }
    text
}

fn document(text: &str, names: &[(String, Option<String>)]) -> String {
    let known = parse(text);
    let is_new = |entry: &&(String, Option<String>)| known.get(&entry.0).is_none();
    let names: Vec<&(String, Option<String>)> = names.iter().filter(is_new).collect();
    if names.is_empty() {
        return text.to_owned();
    }
    let newline = newline_of(text);
    let mut added = closed(text);
    let is_open = |last: &str| !last.trim().is_empty();
    if text.lines().next_back().is_some_and(is_open) {
        added.push_str(newline);
    }
    for (name, comment) in names {
        if let Some(comment) = comment {
            added.push_str("# ");
            added.push_str(comment);
            added.push_str(newline);
        }
        added.push_str(name);
        added.push('=');
        added.push_str(newline);
    }
    added
}

fn ignore(text: &str, paths: &[String]) -> String {
    let newline = newline_of(text);
    let mut added = closed(text);
    // A line break in a name would start another pattern.
    let paths = paths.iter();
    for path in paths.filter(|path| !path.contains(['\n', '\r'])) {
        let mut line = "/".to_owned();
        for c in path.chars() {
            // Folders such as `app/[slug]` are not patterns.
            if matches!(c, '*' | '?' | '[' | '\\') {
                line.push('\\');
            }
            line.push(c);
        }
        if !text.lines().any(|known| known.trim_end() == line) {
            added.push_str(&line);
            added.push_str(newline);
        }
    }
    added
}

fn rename(text: &str, name: &str, meant: &str) -> Option<String> {
    let document = parse(text);
    if document.get(name).is_none() || document.get(meant).is_some() {
        return None;
    }
    let mut lines: Vec<String> = raw_lines(text).into_iter().map(str::to_owned).collect();
    for entry in document.entries.iter().filter(|entry| entry.key == name) {
        let line = &mut lines[entry.line - 1];
        let exported = line.trim_start().strip_prefix("export");
        let exported = exported.filter(|rest| rest.starts_with(char::is_whitespace));
        let start = exported.map_or(0, |rest| line.len() - rest.len());
        let at = start + line[start..].find(name)?;
        line.replace_range(at..at + name.len(), meant);
    }
    Some(lines.concat())
}

fn remove(text: &str, names: &[String]) -> String {
    let lines = raw_lines(text);
    let is_blank = |line: usize| lines.get(line).is_none_or(|text| text.trim().is_empty());
    let is_comment = |line: usize| {
        let text = lines.get(line).map(|text| text.trim_start());
        text.is_some_and(|text| text.starts_with('#'))
    };
    let mut is_gone = vec![false; lines.len()];
    let entries = parse(text).entries.into_iter();
    for entry in entries.filter(|entry| names.contains(&entry.key)) {
        is_gone[entry.line - 1..entry.last_line].fill(true);
    }
    let mut at = 0;
    while at < lines.len() {
        if !is_gone[at] {
            at += 1;
            continue;
        }
        let mut start = at;
        while at < lines.len() && is_gone[at] {
            at += 1;
        }
        // Lines above that only explain what goes. Below a heading for more names they stay.
        if is_blank(at) || is_comment(at) {
            while start > 0 && is_comment(start - 1) && !lines[start - 1].contains('=') {
                start -= 1;
                is_gone[start] = true;
            }
        }
        // One of the two empty lines around it is enough.
        if start > 0 && is_blank(start - 1) && is_blank(at) {
            is_gone[start - 1] = true;
        }
    }
    let lines = lines.iter().zip(&is_gone);
    lines
        .filter(|(_, is_gone)| !**is_gone)
        .map(|(line, _)| *line)
        .collect()
}

/// The lines of a text, without the empty one behind the last line break.
fn lines_of(text: &str) -> Vec<&str> {
    let mut lines = raw_lines(text);
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// The lines that differ, without values when the text is an env file.
fn diff(old: &str, new: &str, is_env_file: bool) -> Diff {
    let shown = |text: &str| -> Vec<String> {
        if is_env_file {
            without_values(text)
        } else {
            let lines = raw_lines(text).into_iter();
            lines.map(|line| line.trim_end().to_owned()).collect()
        }
    };
    let (old_shown, new_shown) = (shown(old), shown(new));
    let (old_lines, new_lines) = (lines_of(old), lines_of(new));
    let mut hash = Sha256::new();
    let mut add_to_hash = |sign: &str, line: &str| {
        let line = line.trim_end_matches(['\r', '\n']);
        hash.update(sign);
        hash.update(line.len().to_le_bytes());
        hash.update(line);
    };
    let mut changes: Vec<Change> = Vec::new();
    for (gone, come) in differences(&old_lines, &new_lines) {
        let mut gone = gone.into_iter();
        let mut come = come.into_iter();
        loop {
            let (before, after) = (gone.next(), come.next());
            let Some(line) = before.or(after) else {
                break;
            };
            if let Some(line) = before {
                add_to_hash("-", old_lines[line]);
            }
            if let Some(line) = after {
                add_to_hash("+", new_lines[line]);
            }
            changes.push(Change {
                line: line + 1,
                before: before.map(|line| old_shown[line].clone()),
                after: after.map(|line| new_shown[line].clone()),
            });
        }
    }
    Diff {
        changes,
        seen: hash.finalize().into(),
    }
}

/// Lines that go and lines that come, by place. Uses the longest common subsequence.
fn differences(old: &[&str], new: &[&str]) -> Vec<(Vec<usize>, Vec<usize>)> {
    let same = |left: &str, right: &str| {
        let ends = ['\r', '\n'];
        left.trim_end_matches(ends) == right.trim_end_matches(ends)
    };
    let both = old.iter().zip(new);
    let start = both.take_while(|(old, new)| same(old, new)).count();
    let both = old[start..].iter().rev().zip(new[start..].iter().rev());
    let end = both.take_while(|(old, new)| same(old, new)).count();
    let old = &old[start..old.len() - end];
    let new = &new[start..new.len() - end];
    let width = new.len() + 1;
    if old.len().saturating_mul(new.len()) > MAX_PAIRS {
        let gone = (start..start + old.len()).collect();
        return vec![(gone, (start..start + new.len()).collect())];
    }
    // How many lines are the same from each pair of lines on.
    let mut common = vec![0_u32; (old.len() + 1) * width];
    for left in (0..old.len()).rev() {
        for right in (0..new.len()).rev() {
            common[left * width + right] = if same(old[left], new[right]) {
                common[(left + 1) * width + right + 1] + 1
            } else {
                common[(left + 1) * width + right].max(common[left * width + right + 1])
            };
        }
    }
    let mut found = Vec::new();
    let (mut gone, mut come) = (Vec::new(), Vec::new());
    let (mut left, mut right) = (0, 0);
    while left < old.len() || right < new.len() {
        let is_same = left < old.len() && right < new.len() && same(old[left], new[right]);
        if is_same {
            found.push((std::mem::take(&mut gone), std::mem::take(&mut come)));
            left += 1;
            right += 1;
        } else if right == new.len()
            || (left < old.len()
                && common[(left + 1) * width + right] >= common[left * width + right + 1])
        {
            gone.push(start + left);
            left += 1;
        } else {
            come.push(start + right);
            right += 1;
        }
    }
    found.push((gone, come));
    found
}

/// The lines of an env file with `…` in place of everything that is a value or can be one.
fn without_values(text: &str) -> Vec<String> {
    let lines = raw_lines(text).into_iter();
    let mut shown: Vec<String> = lines
        .map(|line| {
            let line = line.trim_end();
            let is_plain = line.is_empty() || line.trim_start().starts_with('#');
            match line.split_once('=') {
                // `# OLD_KEY=value`
                Some((name, value)) if is_plain && !value.trim().is_empty() => {
                    format!("{name}={HIDDEN}")
                }
                _ if is_plain => line.to_owned(),
                _ => HIDDEN.to_owned(),
            }
        })
        .collect();
    for entry in parse(text).entries {
        let lines = &mut shown[entry.line - 1..entry.last_line];
        lines.fill(HIDDEN.to_owned());
        let value = if entry.value.is_empty() { "" } else { HIDDEN };
        lines[0] = format!("{}={value}", entry.key);
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// `- before` and `+ after` for every change.
    fn shown(edit: &Edit, text: &str) -> Vec<String> {
        let changes = edit.diff(text).unwrap().changes;
        let mut lines = Vec::new();
        for change in changes {
            lines.extend(change.before.map(|it| format!("{} - {it}", change.line)));
            lines.extend(change.after.map(|it| format!("{} + {it}", change.line)));
        }
        lines
    }

    #[test]
    fn adds_names_to_a_template() {
        let edit = Edit::Document(vec![
            ("API_KEY".to_owned(), None),
            ("PORT".to_owned(), Some("Where it listens.".to_owned())),
        ]);
        let text = "# Keys\r\nAPI_KEY=\r\nSITE=a";
        let expected = format!("{text}\r\n\r\n# Where it listens.\r\nPORT=\r\n");
        assert_eq!(edit.apply(text).unwrap(), expected);
        assert_eq!(
            shown(&edit, text),
            ["4 + ", "5 + # Where it listens.", "6 + PORT="]
        );
        let whole = "API_KEY=\n# Where it listens.\nPORT=\n";
        assert_eq!(edit.apply("").unwrap(), whole);
    }

    #[test]
    fn ignores_files_and_not_patterns() {
        let edit = Edit::Ignore(owned(&[".env", "app/[slug]/.env"]));
        let text = "node_modules\n/.env";
        let expected = "node_modules\n/.env\n/app/\\[slug]/.env\n";
        assert_eq!(edit.apply(text).unwrap(), expected);
        assert_eq!(shown(&edit, text), ["3 + /app/\\[slug]/.env"]);
        let edit = Edit::Ignore(owned(&["new\n!*/.env"]));
        assert_eq!(edit.apply(text).unwrap(), "node_modules\n/.env\n");
    }

    #[test]
    fn renames_without_touching_or_showing_the_value() {
        let edit = Edit::Rename("DATABSE_URL".to_owned(), "DATABASE_URL".to_owned());
        let text = "A=1\nexport DATABSE_URL='DATABSE_URL@host' # DATABSE_URL\n";
        let expected = "A=1\nexport DATABASE_URL='DATABSE_URL@host' # DATABSE_URL\n";
        assert_eq!(edit.apply(text).unwrap(), expected);
        assert_eq!(
            shown(&edit, text),
            ["2 - DATABSE_URL=…", "2 + DATABASE_URL=…"]
        );
        assert_eq!(edit.apply("DATABSE_URL=1\nDATABASE_URL=2\n"), None);
        assert_eq!(edit.apply("A=1\n"), None);
        let edit = Edit::Rename("port".to_owned(), "PORT".to_owned());
        assert_eq!(edit.apply("export port=1\n").unwrap(), "export PORT=1\n");
    }

    #[test]
    fn removes_names_with_their_comments() {
        let text = "# Stripe\nSTRIPE_KEY=\nSTRIPE_OLD=x\n\n# Mail, not used\nMAIL_KEY=\n\n\
                    # A=1\nTAIL=\n";
        let edit = Edit::Remove(owned(&["STRIPE_OLD", "MAIL_KEY", "TAIL"]));
        let expected = "# Stripe\nSTRIPE_KEY=\n\n# A=1\n";
        assert_eq!(edit.apply(text).unwrap(), expected);
        assert_eq!(
            shown(&edit, text),
            [
                "3 - STRIPE_OLD=…",
                "5 - # Mail, not used",
                "6 - MAIL_KEY=",
                "7 - ",
                "9 - TAIL=",
            ]
        );
        // The heading stays when only the first of its names goes.
        let edit = Edit::Remove(owned(&["STRIPE_KEY"]));
        let left = edit.apply(text).unwrap();
        assert!(left.starts_with("# Stripe\nSTRIPE_OLD=x\n\n"), "{left}");
    }

    #[test]
    fn hides_values_over_several_lines() {
        let text = "KEY=\"first\nsecond=\n\"\nnot a line\n# OLD=secret\n# note\nEMPTY=\n";
        let expected = ["KEY=…", "…", "…", "…", "# OLD=…", "# note", "EMPTY=", ""];
        assert_eq!(without_values(text), expected);
    }

    #[test]
    fn the_hash_is_about_the_changed_lines_only() {
        let edit = Edit::Rename("A".to_owned(), "B".to_owned());
        let seen = |text: &str| edit.diff(text).unwrap().seen;
        assert_eq!(seen("A=1\n"), seen("OTHER=2\nA=1\n"));
        // The value is hidden, but a new one is noticed.
        assert_ne!(seen("A=1\n"), seen("A=2\n"));
    }
}
