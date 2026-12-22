//! Names in commands that people and AI agents copy into a shell.
//!
//! A repository decides what its files, folders and variables are called, so their names never go
//! into a shown command as they are. Commands that run here do not need this: they get their
//! arguments one by one, without a shell.

/// `word` as POSIX shells read it back. Plain words stay as they are.
pub fn quote(word: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./:,+@%=".contains(c);
    // zsh looks for a program called `x` when a word is `=x`.
    if !word.is_empty() && !word.starts_with('=') && word.chars().all(is_plain) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The name of a file, folder or variable as one word of a command.
///
/// `None` when no quotes make it safe in every usual shell, for example with a line break in it.
/// Then there is no command to show.
pub fn quote_name(name: &str) -> Option<String> {
    if name.chars().any(is_hidden) {
        return None;
    }
    // Else it is an option, or an instruction to git such as `:!file`.
    let path = format!("./{name}");
    let has_job = name.starts_with(['-', ':']);
    let name = if has_job { path.as_str() } else { name };
    if cfg!(windows) {
        return quote_for_windows(name);
    }
    // In fish `\'` is a quote also between quotes, in other shells it is not.
    (!name.contains('\\')).then(|| quote(name))
}

/// `cmd`, PowerShell and Git Bash agree about double quotes when none of the special characters
/// is between them.
fn quote_for_windows(name: &str) -> Option<String> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./:+".contains(c);
    if !name.is_empty() && name.chars().all(is_plain) {
        return Some(name.to_owned());
    }
    let is_special = |c: char| "\"$`%\u{201c}\u{201d}\u{201e}".contains(c);
    let is_safe = !name.contains(is_special) && !name.ends_with('\\');
    is_safe.then(|| format!("\"{name}\""))
}

/// Whether a terminal acts on the character, or people do not see it. Some of them change the
/// direction of the text around them.
pub fn is_hidden(c: char) -> bool {
    let is_invisible = matches!(
        c,
        '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}'
    );
    c.is_control() || is_invisible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_words_that_are_not_plain() {
        assert_eq!(quote("--app=web"), "--app=web");
        assert_eq!(quote(""), "''");
        assert_eq!((quote("=ls"), quote("~")), ("'=ls'".into(), "'~'".into()));
        assert_eq!(quote("echo it's"), r"'echo it'\''s'");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_name_is_one_word_that_does_nothing() {
        let cases = [
            ("apps/web", "apps/web"),
            ("@acme/web", "@acme/web"),
            ("a b", "'a b'"),
            ("it's", r"'it'\''s'"),
            ("$(touch x)", "'$(touch x)'"),
            ("`touch x`", "'`touch x`'"),
            ("a;b", "'a;b'"),
            ("-rf", "./-rf"),
            ("-a b", "'./-a b'"),
            (":!web", "'./:!web'"),
            ("grün", "'grün'"),
        ];
        for (name, quoted) in cases {
            assert_eq!(quote_name(name).as_deref(), Some(quoted), "{name}");
        }
        assert_eq!(quote_name(r"a\';b"), None);
    }

    #[test]
    fn there_is_no_command_with_characters_nobody_sees() {
        for name in [
            "new\nline",
            "a\rb",
            "a\u{1b}[2Kb",
            "a\u{202e}b",
            "a\u{200b}",
        ] {
            assert_eq!(quote_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn windows_has_three_shells() {
        let cases = [
            ("apps/web", Some("apps/web")),
            ("a b", Some("\"a b\"")),
            ("it's", Some("\"it's\"")),
            ("a&b", Some("\"a&b\"")),
            ("a,b", Some("\"a,b\"")),
            (r"C:\a b", Some("\"C:\\a b\"")),
            (r"C:\a b\", None),
            ("$(touch x)", None),
            ("%PATH%", None),
            ("`n", None),
        ];
        for (name, quoted) in cases {
            assert_eq!(quote_for_windows(name).as_deref(), quoted, "{name}");
        }
    }
}
