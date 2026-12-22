//! Command lines as people see them, in questions and in the log.
//!
//! The command comes from an agent, so it is not trusted: secrets are replaced, and characters
//! that could change what a terminal shows are written out.

use envsift_core::quote::{is_hidden, quote};
use envsift_core::rules::rules;
use envsift_core::scrub::{Scrubber, is_secret_name, is_sensitive};

use super::grants::unix_from_iso;
use crate::ui::{Text, Theme};

/// Shown for a secret that was typed into the command.
const HIDDEN: &str = "[hidden]";
/// Names of variables in one line.
const MAX_NAMES: usize = 8;
/// The same where every command has such a line.
pub const FEW_NAMES: usize = 3;
/// Least room for text next to its indentation.
const MIN_ROOM: usize = 20;

/// The whole command line, quoted like in a shell.
pub fn command_line(argv: &[String], scrubber: &Scrubber) -> String {
    let mut words = Vec::with_capacity(argv.len());
    let mut after_secret_flag = false;
    for word in argv {
        // Hide values, never commands: a person has to see everything that runs.
        let value = !word.starts_with('-') && !word.contains(char::is_whitespace);
        words.push(if after_secret_flag && value {
            HIDDEN.to_owned()
        } else {
            let pieces = word.split_inclusive(char::is_whitespace);
            quote(&pieces.map(hide_assignment).collect::<String>())
        });
        // `--password hunter2`
        after_secret_flag = word.starts_with('-') && !word.contains('=') && is_secret_name(word);
    }
    printable(&hide_known_keys(&scrubber.scrub_str(&words.join(" "))))
}

/// `text` cut to `limit` characters, with a note about what is missing.
pub fn shorten(text: &str, limit: usize) -> String {
    let length = text.chars().count();
    if length <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{kept}… (+{} characters)", length - limit)
}

/// `A, B and 3 more`.
pub fn names(names: &[String]) -> String {
    first_names(names, MAX_NAMES)
}

/// [`names`] with another limit.
pub fn first_names(names: &[String], limit: usize) -> String {
    let shown: Vec<&str> = names.iter().take(limit).map(String::as_str).collect();
    let shown = shown.join(", ");
    match names.len().saturating_sub(limit) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// `text` with long lines broken between words, because a terminal breaks them inside of one.
/// What goes on below stays indented like the start of its line, also behind the signs of a diff.
pub fn wrap(text: &str, width: usize) -> String {
    let wrapped = text.split('\n').map(|line| {
        if Text::from(line).width() <= width {
            return line.to_owned();
        }
        let rest = line.trim_start_matches([' ', '+', '-']);
        let start = &line[..line.len() - rest.len()];
        let room = width.saturating_sub(start.len()).max(MIN_ROOM);
        let pieces = Text::from(rest).wrap(room);
        let pieces: Vec<String> = pieces.iter().map(|it| Theme::plain().paint(it)).collect();
        start.to_owned() + &pieces.join(&format!("\n{}", " ".repeat(start.len())))
    });
    wrapped.collect::<Vec<_>>().join("\n")
}

/// `2026-12-22 10:00:05 UTC` for an RFC 3339 time.
pub fn exact(time: &str) -> String {
    match time.strip_suffix('Z') {
        Some(time) => time.replace('T', " ") + " UTC",
        None => time.to_owned(),
    }
}

/// `3 min ago` for an RFC 3339 time.
pub fn ago(time: &str, now: i64) -> String {
    let Some(then) = unix_from_iso(time) else {
        return time.to_owned();
    };
    match now.saturating_sub(then) {
        ..5 => "just now".to_owned(),
        seconds @ ..60 => format!("{seconds} s ago"),
        seconds @ ..3600 => format!("{} min ago", seconds / 60),
        seconds @ ..86_400 => format!("{} h ago", seconds / 3600),
        seconds => format!("{} d ago", seconds / 86_400),
    }
}

/// Replaces control characters and invisible or direction-changing characters with their code.
pub fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden(c) {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

/// Hides the value in `API_TOKEN=...` and `--token=...`, up to the end of the shell word.
fn hide_assignment(word: &str) -> String {
    let Some((name, rest)) = word.split_once('=') else {
        return word.to_owned();
    };
    let ends = |c: char| c.is_whitespace() || ";|&()<>`".contains(c);
    let (value, after) = rest.split_at(rest.find(ends).unwrap_or(rest.len()));
    let value = value.trim_matches(['"', '\'']);
    if value.starts_with('$') || !is_sensitive(name, value) {
        return word.to_owned();
    }
    format!("{name}={HIDDEN}{after}")
}

/// Hides keys of known services, wherever they come from.
fn hide_known_keys(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut done = 0;
    for found in rules().find(text) {
        if !found.rule.is_secret() || found.start < done {
            continue;
        }
        shown.push_str(&text[done..found.start]);
        shown.push_str(HIDDEN);
        done = found.end;
    }
    shown.push_str(&text[done..]);
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(argv: &[&str]) -> String {
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_owned()).collect();
        let scrubber = Scrubber::new([("DB_PASSWORD", "it's-a-secret")]).unwrap();
        command_line(&argv, &scrubber)
    }

    #[test]
    fn shows_where_words_start_and_end() {
        assert_eq!(line(&["npm", "run", "build"]), "npm run build");
        assert_eq!(line(&["sh", "-c", "echo a b"]), "sh -c 'echo a b'");
        assert_eq!(line(&["echo", "", "it's"]), "echo '' 'it'\\''s'");
    }

    #[test]
    fn hides_secrets_in_arguments() {
        let live = ["sk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
        assert_eq!(line(&["login", "it's-a-secret"]), "login '[DB_PASSWORD]'");
        assert_eq!(line(&["curl", "-u", &live]), "curl -u [hidden]");
        assert_eq!(
            line(&["env", "API_TOKEN=hunter2hunter2", "npm", "test"]),
            "env 'API_TOKEN=[hidden]' npm test"
        );
        assert_eq!(
            line(&["x", "--password", "hunter2"]),
            "x --password [hidden]"
        );
        assert_eq!(
            line(&["x", "--password", "--force"]),
            "x --password --force"
        );
        assert_eq!(
            line(&["sh", "-c", "echo $API_TOKEN"]),
            "sh -c 'echo $API_TOKEN'"
        );
    }

    #[test]
    fn shows_everything_that_runs() {
        assert_eq!(
            line(&[
                "sh",
                "-c",
                "API_TOKEN=hunter2hunter2;rm -rf / && PASS=\"hunter2\" x"
            ]),
            "sh -c 'API_TOKEN=[hidden];rm -rf / && PASS=[hidden] x'"
        );
        assert_eq!(
            line(&["x", "--token", "a; rm -rf /"]),
            "x --token 'a; rm -rf /'"
        );
    }

    #[test]
    fn cannot_change_what_the_terminal_shows() {
        let shown = line(&["rm", "-rf", "/\r\u{1b}[2Knpm test\u{202e}\nok"]);
        assert_eq!(shown, "rm -rf '/\\r\\u{1b}[2Knpm test\\u{202e}\\nok'");
    }

    #[test]
    fn breaks_lines_between_words() {
        let text = "A person wants to run this\n\n  npm run deploy --with-a-flag --and-more\n";
        assert_eq!(
            wrap(text, 24),
            "A person wants to run\nthis\n\n  npm run deploy\n  --with-a-flag\n  --and-more\n"
        );
        assert_eq!(wrap(text, 80), text);
        // In a diff, and a word that has no room.
        let diff = "+- Do not read `.env*` files here\n+  \"Read(~/.config/envsift/**)\",";
        assert_eq!(
            wrap(diff, 23),
            "+- Do not read `.env*`\n   files here\n+  \"Read(~/.config/envsift/**)\","
        );
    }

    #[test]
    fn names_the_first_ones() {
        let all = ["A", "B", "C", "D"].map(str::to_owned);
        assert_eq!(names(&all), "A, B, C, D");
        assert_eq!(first_names(&all, 3), "A, B, C and 1 more");
        assert_eq!(first_names(&all[..3], 3), "A, B, C");
    }

    #[test]
    fn says_the_zone_of_a_time() {
        assert_eq!(exact("2026-12-22T10:00:05Z"), "2026-12-22 10:00:05 UTC");
        assert_eq!(exact("soon"), "soon");
    }

    #[test]
    fn says_what_is_cut_off() {
        assert_eq!(shorten("abcdef", 6), "abcdef");
        assert_eq!(shorten("abcdefgh", 6), "abcdef… (+2 characters)");
    }
}
