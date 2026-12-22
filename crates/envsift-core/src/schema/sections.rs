//! Headings in the comments of an example file.
//!
//! People group variables in many ways: `# --- Stripe ---`, a title between two lines of `####`,
//! an underlined title, `#   - DATABASE ********`, or a short `# Stripe` above a few variables.

use super::Comment;

/// Characters used to draw lines around headings.
const DECORATION: &[char] = &['*', '=', '-', '#', '~', '_', '+', '─', '━', '—', '═'];

/// Fewest decoration characters in a row that make a line or a heading.
const MIN_DECORATION: usize = 3;

/// Longest heading, in characters.
const MAX_HEADING_LEN: usize = 60;

/// Most words in a short title without decoration.
const MAX_TITLE_WORDS: usize = 4;

/// First words of a sentence about a variable, which is not a title.
const SENTENCE_STARTS: &[&str] = &[
    "A", "Add", "An", "Change", "Default", "Defaults", "Disable", "Enable", "Example", "For",
    "Generate", "Get", "If", "Leave", "Must", "Note", "Only", "Optional", "Required", "See", "Set",
    "The", "This", "To", "Use", "Used", "Whether", "Your",
];

/// A heading above a group of variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Heading {
    pub title: String,
    /// Whether the heading says that its variables are required or optional.
    pub required: Option<bool>,
}

/// What a block of comment lines does to the current section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Change {
    Keep,
    /// A line of decoration without a title ends the section.
    Close,
    Open(Heading),
}

/// Reads the headings of a comment block. Returns the change and the index of the first line
/// after the last heading, where the comments about the next variable start. `detached` blocks
/// are followed by a blank line; one short title alone is a heading then.
pub(super) fn split(block: &[Comment<'_>], detached: bool) -> (Change, usize) {
    if let ([only], true) = (block, detached) {
        if let Some(heading) = decorated_title(only.text).or_else(|| title(only.text)) {
            return (Change::Open(heading), 1);
        }
    }
    let mut change = Change::Keep;
    let mut rest = 0;
    let mut at = 0;
    while at < block.len() {
        let text = block[at].text;
        if is_rule(text) {
            if let Some(heading) = boxed_title(&block[at..]) {
                change = Change::Open(heading);
                at += 3;
                rest = at;
                continue;
            }
            let underlined = (at == rest + 1).then(|| title(block[rest].text)).flatten();
            let under_heading = at == rest && matches!(change, Change::Open(_));
            if let Some(heading) = underlined {
                change = Change::Open(heading);
            } else if !under_heading {
                change = Change::Close;
            }
            rest = at + 1;
        } else if let Some(heading) = decorated_title(text) {
            change = Change::Open(heading);
            rest = at + 1;
        }
        at += 1;
    }
    (change, rest)
}

/// A short title such as `Stripe` or `Stripe (optional)`, from a line without decoration.
pub(super) fn title(text: &str) -> Option<Heading> {
    let end = [" – ", " — ", " - ", " (", ": "]
        .iter()
        .filter_map(|separator| text.find(separator))
        .min()
        .unwrap_or(text.len());
    let short = text[..end].trim_end_matches([':', ' ']);
    let first = short.split_whitespace().next()?;
    let starts_well = first.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit())
        && !SENTENCE_STARTS.contains(&first);
    let plain = !short.ends_with('.') && !short.contains("://") && !short.contains(['=', '`', '@']);
    let words = short.split_whitespace().count();
    (starts_well && plain && words <= MAX_TITLE_WORDS)
        .then(|| heading(short, text))
        .flatten()
}

/// Whether a line only draws a line.
fn is_rule(text: &str) -> bool {
    text.chars().count() >= MIN_DECORATION && text.chars().all(|c| DECORATION.contains(&c))
}

/// The title of a line, any title, and another line.
fn boxed_title(block: &[Comment<'_>]) -> Option<Heading> {
    let [_, middle, end, ..] = block else {
        return None;
    };
    let boxed = is_rule(end.text) && !is_rule(middle.text) && !middle.text.starts_with('@');
    boxed.then(|| heading(middle.text, middle.text)).flatten()
}

/// `--- Stripe ---`, `DATABASE *****` or `- DATABASE`.
fn decorated_title(text: &str) -> Option<Heading> {
    let bullet = text.strip_prefix("- ").is_some_and(is_capitals);
    let decorated = is_drawn(text.chars()) || is_drawn(text.chars().rev()) || bullet;
    // `-----BEGIN PRIVATE KEY-----` in a comment shows what a value looks like.
    let is_pem = text.contains("-BEGIN ") || text.contains("-END ");
    (decorated && !is_pem)
        .then(|| heading(text, text))
        .flatten()
}

/// Whether a text starts with a line of the same decoration character.
fn is_drawn(mut text: impl Iterator<Item = char>) -> bool {
    text.next().is_some_and(|first| {
        DECORATION.contains(&first)
            && text.take_while(|next| *next == first).count() + 1 >= MIN_DECORATION
    })
}

fn heading(title: &str, line: &str) -> Option<Heading> {
    let title = title
        .trim_matches(|c: char| DECORATION.contains(&c) || c.is_whitespace() || c == ':')
        .to_owned();
    let usable = title.chars().any(char::is_alphabetic) && title.chars().count() <= MAX_HEADING_LEN;
    usable.then(|| Heading {
        title,
        required: said_in_heading(line),
    })
}

fn said_in_heading(line: &str) -> Option<bool> {
    let lower = line.to_lowercase();
    if lower.contains("optional") || lower.contains("not required") {
        return Some(false);
    }
    lower.contains("required").then_some(true)
}

fn is_capitals(text: &str) -> bool {
    text.chars().any(char::is_alphabetic) && !text.chars().any(char::is_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block<'a>(lines: &[&'a str]) -> Vec<Comment<'a>> {
        lines
            .iter()
            .enumerate()
            .map(|(index, text)| Comment {
                line: index + 1,
                text,
            })
            .collect()
    }

    fn opened(lines: &[&str]) -> Option<(String, Option<bool>, usize)> {
        match split(&block(lines), false) {
            (Change::Open(heading), rest) => Some((heading.title, heading.required, rest)),
            _ => None,
        }
    }

    #[test]
    fn reads_every_heading_style() {
        let stars = format!("- DATABASE {}", "*".repeat(40));
        let cases: [(&[&str], &str, usize); 6] = [
            (&[&stars], "DATABASE", 1),
            (&["--- Stripe ---", "Used for payments."], "Stripe", 1),
            (
                &["====", "DOCKER CONFIGURATION", "====", "Ports."],
                "DOCKER CONFIGURATION",
                3,
            ),
            (&["####", "### Queue ###", "####"], "Queue", 3),
            (&["Object storage", "--------------"], "Object storage", 2),
            (&["- NEXTAUTH", "@see: https://example.com"], "NEXTAUTH", 1),
        ];
        for (lines, title, rest) in cases {
            assert_eq!(
                opened(lines),
                Some((title.to_owned(), None, rest)),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn headings_can_say_what_is_required() {
        let required = opened(&["#####", "##### REQUIRED ENV VARS #####", "#####"]);
        assert_eq!(required.unwrap().1, Some(true));
        let optional = opened(&["##### OPTIONAL ENV VARS #####"]);
        assert_eq!(optional.unwrap().1, Some(false));
    }

    #[test]
    fn a_line_without_a_title_ends_the_section() {
        assert_eq!(split(&block(&["*****"]), true), (Change::Close, 1));
        let closed = ["- LICENSE *****", "This project is free.", "*****"];
        assert_eq!(split(&block(&closed), true), (Change::Close, 3));
    }

    #[test]
    fn descriptions_are_not_headings() {
        assert_eq!(split(&block(&["Stripe"]), false), (Change::Keep, 0));
        assert_eq!(opened(&["The API key.", "Ask in #backend."]), None);
        assert_eq!(opened(&["-----BEGIN PRIVATE KEY-----"]), None);
        assert_eq!(opened(&["Example: ()!*&.;+=—"]), None);
        let sentences = [
            "Set this to 1",
            "Used by the worker",
            "0 = false, 1=true",
            "api v2",
            "Done.",
        ];
        for text in sentences {
            assert_eq!(title(text), None, "{text}");
        }
        assert_eq!(
            title("Stripe – used for subscriptions").unwrap().title,
            "Stripe"
        );
        assert_eq!(title("Mail (optional)").unwrap().required, Some(false));
    }
}
