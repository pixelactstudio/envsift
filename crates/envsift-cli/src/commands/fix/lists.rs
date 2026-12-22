//! Adding names to a list in `turbo.json` without touching anything else in the file.

use std::ops::Range;

/// Where a list is: the keys that lead to it.
pub type Place = &'static [&'static str];

/// Lists for every task of every package.
pub const GLOBAL: &[Place] = &[&["globalEnv"], &["global", "env"]];

/// Lists for the build. `pipeline` is what turbo 1 calls `tasks`.
pub const BUILD: &[Place] = &[&["tasks", "build", "env"], &["pipeline", "build", "env"]];

/// How many names the list at `place` has. `None` without such a list.
pub fn length(text: &str, place: &[&str]) -> Option<usize> {
    let list = list_at(text, place)?;
    Some(items(text, &list).len())
}

/// `text` with `names` added to the list at `place`: where they belong when the list is sorted,
/// else at its end. `None` when there is no such list.
pub fn add(text: &str, place: &[&str], names: &[String]) -> Option<String> {
    let list = list_at(text, place)?;
    let known = items(text, &list);
    let name_at = |item: &Range<usize>| &text[item.start + 1..item.end - 1];
    let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
    names.retain(|name| !known.iter().any(|item| name_at(item) == *name));
    names.sort_unstable();
    let Some(tail) = known.last() else {
        let names: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
        let (before, after) = (&text[..list.start], &text[list.end..]);
        return Some(format!("{before}[{}]{after}", names.join(", ")));
    };

    // Between two names there is a line break with the same indent, or only a space.
    let line = text[..tail.start].rfind('\n').map_or(0, |at| at + 1);
    let indent = &text[line..tail.start];
    let gap = if line <= list.start || !indent.trim().is_empty() {
        " ".to_owned()
    } else if text[..line].ends_with("\r\n") {
        format!("\r\n{indent}")
    } else {
        format!("\n{indent}")
    };
    let is_sorted = known.len() > 1 && known.is_sorted_by_key(name_at);
    let mut added = String::with_capacity(text.len() + 64);
    let mut copied = 0;
    for name in names {
        let next = known.iter().find(|item| name < name_at(item));
        let (at, entry) = match next.filter(|_| is_sorted) {
            Some(next) => (next.start, format!("\"{name}\",{gap}")),
            None => (tail.end, format!(",{gap}\"{name}\"")),
        };
        added.push_str(&text[copied..at]);
        added.push_str(&entry);
        copied = at;
    }
    added.push_str(&text[copied..]);
    Some(added)
}

/// Where the list at `place` is, with its brackets.
fn list_at(text: &str, place: &[&str]) -> Option<Range<usize>> {
    let mut json = Json { text, at: 0 };
    json.skip_space();
    for key in place {
        json.enter(key)?;
    }
    let start = json.at;
    if !text[start..].starts_with('[') {
        return None;
    }
    json.skip_value()?;
    Some(start..json.at)
}

/// The strings in a list, with their quotes.
fn items(text: &str, list: &Range<usize>) -> Vec<Range<usize>> {
    let mut json = Json {
        text: &text[..list.end - 1],
        at: list.start + 1,
    };
    let mut items = Vec::new();
    loop {
        json.skip_space();
        let start = json.at;
        if json.skip_value().is_none() {
            return items;
        }
        if text[start..].starts_with('"') {
            items.push(start..json.at);
        }
        json.skip_space();
        if json.rest().starts_with(',') {
            json.at += 1;
        }
    }
}

/// A place in a JSON file that may have comments and trailing commas.
struct Json<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Json<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    /// Skips white space and comments.
    fn skip_space(&mut self) {
        loop {
            let rest = self.rest();
            let is_space = |c: char| c.is_whitespace() || c == '\u{feff}';
            let space = rest.len() - rest.trim_start_matches(is_space).len();
            self.at += if space > 0 {
                space
            } else if rest.starts_with("//") {
                rest.find('\n').unwrap_or(rest.len())
            } else if rest.starts_with("/*") {
                rest.find("*/").map_or(rest.len(), |at| at + 2)
            } else {
                return;
            };
        }
    }

    /// Skips one value. `None` when there is none.
    fn skip_value(&mut self) -> Option<()> {
        let rest = self.rest();
        match rest.chars().next()? {
            '"' => {
                let mut is_escaped = false;
                let end = rest[1..].find(|c: char| {
                    let is_end = c == '"' && !is_escaped;
                    is_escaped = c == '\\' && !is_escaped;
                    is_end
                })?;
                self.at += end + 2;
            }
            '[' | '{' => {
                // Counted, because a call for each level could use up the stack.
                let mut depth = 0_usize;
                loop {
                    match self.rest().chars().next()? {
                        '[' | '{' => depth += 1,
                        ']' | '}' => depth -= 1,
                        ',' | ':' => {}
                        _ => {
                            self.skip_value()?;
                            self.skip_space();
                            continue;
                        }
                    }
                    self.at += 1;
                    if depth == 0 {
                        break;
                    }
                    self.skip_space();
                }
            }
            _ => {
                let is_end = |c: char| c.is_whitespace() || ",:]}/".contains(c);
                let end = rest.find(is_end).filter(|&end| end > 0)?;
                self.at += end;
            }
        }
        Some(())
    }

    /// Goes from an object to the value of `key` in it.
    fn enter(&mut self, key: &str) -> Option<()> {
        if !self.rest().starts_with('{') {
            return None;
        }
        self.at += 1;
        loop {
            self.skip_space();
            if self.rest().starts_with(',') {
                self.at += 1;
                continue;
            }
            let start = self.at;
            self.skip_value()?;
            let is_wanted = self.text[start..self.at].trim_matches('"') == key;
            self.skip_space();
            if !self.rest().starts_with(':') {
                return None;
            }
            self.at += 1;
            self.skip_space();
            if is_wanted {
                return Some(());
            }
            self.skip_value()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn keeps_comments_order_and_everything_else() {
        let text = "{\n  // \"globalEnv\": [\"NOT_THIS\"]\n  \"globalEnv\": [\n    \
                    \"DATABASE_URL\",\n    \"API_KEY\" // for the worker\n  ],\n  \
                    \"tasks\": { \"build\": { \"env\": [\"SITE_URL\"] } }\n}\n";
        assert_eq!(length(text, &["globalEnv"]), Some(2));
        assert_eq!(length(text, &["tasks", "build", "env"]), Some(1));
        assert_eq!(length(text, &["tasks", "lint", "env"]), None);
        assert_eq!(length(text, &["tasks"]), None);

        let added = add(text, &["globalEnv"], &names(&["WEB_KEY", "API_KEY"])).unwrap();
        let expected = text.replace("\"API_KEY\"", "\"API_KEY\",\n    \"WEB_KEY\"");
        assert_eq!(added, expected);
        let place = ["tasks", "build", "env"];
        let added = add(text, &place, &names(&["B", "A"])).unwrap();
        assert!(added.contains("[\"SITE_URL\", \"A\", \"B\"]"), "{added}");
    }

    #[test]
    fn a_sorted_list_stays_sorted() {
        let text = "{\r\n  \"globalEnv\": [\r\n    \"B\",\r\n    \"D\",\r\n  ]\r\n}";
        let added = add(text, &["globalEnv"], &names(&["E", "C", "A"])).unwrap();
        let expected = "{\r\n  \"globalEnv\": [\r\n    \"A\",\r\n    \"B\",\r\n    \"C\",\r\n    \
                        \"D\",\r\n    \"E\",\r\n  ]\r\n}";
        assert_eq!(added, expected);
    }

    #[test]
    fn fills_an_empty_list() {
        let text = r#"{ "a": [1, "]"], "b": "\"", "pipeline": { "build": { "env": [ ] } } }"#;
        let place = ["pipeline", "build", "env"];
        assert_eq!(length(text, &place), Some(0));
        let added = add(text, &place, &names(&["B", "A"])).unwrap();
        assert_eq!(added, text.replace("[ ]", r#"["A", "B"]"#));
    }

    #[test]
    fn reads_past_very_deep_values() {
        let deep = 200_000;
        let (open, close) = ("[".repeat(deep), "]".repeat(deep));
        let text = format!(r#"{{ "a": {open}{close}, "globalEnv": ["A"] }}"#);
        assert_eq!(length(&text, &["globalEnv"]), Some(1));
        assert_eq!(length(&open, &["globalEnv"]), None);
        let unclosed = format!(r#"{{ "a": {open}"#);
        assert_eq!(length(&unclosed, &["globalEnv"]), None);
    }

    #[test]
    fn gives_up_on_a_broken_file() {
        for text in [
            "",
            "[]",
            "{",
            r#"{"globalEnv": ["A""#,
            r#"{"globalEnv" "A"}"#,
        ] {
            assert_eq!(add(text, &["globalEnv"], &names(&["B"])), None, "{text}");
        }
    }
}
