//! What the plain text above a variable says: a description, where to get a value, how to
//! generate one, and whether the variable is optional.

use std::sync::LazyLock;

use regex::Regex;

use super::{Comment, Generate, constant_regex};
use crate::text::is_env_name;

/// A disabled variable: `# KEY=value`.
static DISABLED: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"^(?:export\s+)?([A-Z][A-Z0-9_]+)\s*="));

/// `openssl rand -base64 32`, `openssl rand -hex 32`.
static OPENSSL: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\bopenssl\s+rand\s+-(base64|hex)\s+(\d+)"));

/// `crypto.randomBytes(32).toString("hex")`.
static NODE: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r#"\brandomBytes\(\s*(\d+)\s*\)\.toString\(\s*\\?["'](base64|hex)"#)
});

/// `secrets.token_hex(32)`, `secrets.token_urlsafe(32)`.
static PYTHON: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\btoken_(?:hex|urlsafe)\(\s*(\d*)\s*\)"));

static UUID: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"\buuidgen\b|\brandomUUID\(|\buuid4\("));

/// Words that say the app works without the variable.
static OPTIONAL: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r"(?i)\boptional\b|\bdeprecated\b|\b(?:only|not) (?:required|needed|necessary)\b|\bif you (?:want|need|use|don't)\b|\bleave (?:it |this )?(?:empty|blank|unset)\b|\bfalls? back to\b|\bdefaults? to\b|\b(?:if|when) (?:it is |this is |left )?(?:blank|empty|not set|omitted|undefined|unset)\b|\b(?:blank|empty|unset) (?:allows|disables|keeps|means|selects|turns|uses)\b",
    )
});

/// Words that say the app does not work without the variable, with the word after them.
static REQUIRED: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r"(?i)(?:^|\bis |\bare |\()required\b\W*(\w*)"));

/// Says that nothing starts without the variable, whatever else the comment says.
static TO_START: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r"(?i)(?:^|\bis |\bare |\()required (?:for [^.,;]{1,40} )?to (?:start|boot)\b")
});

/// Words of a line that tells where to get a value.
static WHERE: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(
        r"(?i)\b(?:get|create|find|obtain|generate|sign up|api keys?|tokens?|dashboard)\b",
    )
});

/// A line that sends people to a page, such as `Learn how to set this up: https://...`.
static LEADS: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r"(?i)\b(?:create|docs|find|get|learn|see|sign up)\b[^.]*\bhttps://\S+$")
});

/// Bytes of `secrets.token_hex()` without a number.
const PYTHON_DEFAULT_BYTES: &str = "32";

/// What the comments about one variable say.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Notes {
    pub description: Option<String>,
    pub link: Option<String>,
    pub generate: Option<Generate>,
    pub required: Option<bool>,
}

/// Reads the comment lines above `name`, and the comment after its value.
pub(super) fn read(name: &str, block: &[Comment<'_>], inline: Option<&str>) -> Notes {
    // `# OTHER=value` is a disabled variable; the lines before it describe that one.
    let start = block
        .iter()
        .rposition(|comment| disabled(comment.text).is_some_and(|other| other != name))
        .map_or(0, |at| at + 1);
    let lines: Vec<&str> = block[start..]
        .iter()
        .map(|comment| comment.text)
        .filter(|text| !text.is_empty() && disabled(text).is_none())
        .chain(inline)
        .collect();
    // A line of decorators or tags (`@see https://...`) is not part of the description.
    let plain: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| !line.starts_with('@'))
        .collect();
    let link = best_link(&lines);
    // The link has its own place, so a line that only leads to it says nothing more.
    let description = plain
        .iter()
        .copied()
        .filter(|line| !LEADS.is_match(line) || find_link(line) != link)
        .collect::<Vec<_>>()
        .join(" ");
    Notes {
        link: link.map(str::to_owned),
        generate: lines.iter().find_map(|line| generator(line)),
        required: required(&plain.join(" ")),
        description: (!description.is_empty()).then_some(description),
    }
}

/// The variable in a disabled assignment (`# KEY=value`).
fn disabled(comment: &str) -> Option<&str> {
    let name = DISABLED.captures(comment)?.get(1)?.as_str();
    is_env_name(name).then_some(name)
}

/// Whether the text calls the variable optional or required. "Required for Google login" says
/// neither: it depends on what the app is used for.
fn required(text: &str) -> Option<bool> {
    if TO_START.is_match(text) {
        return Some(true);
    }
    if OPTIONAL.is_match(text) {
        return Some(false);
    }
    let conditions = ["by", "for", "if", "in", "only", "when", "with"];
    REQUIRED
        .captures_iter(text)
        .filter_map(|found| found.get(1))
        .any(|next| !conditions.contains(&next.as_str().to_lowercase().as_str()))
        .then_some(true)
}

/// How a comment says to make a value.
pub(super) fn generator(text: &str) -> Option<Generate> {
    let spec = if let Some(found) = OPENSSL.captures(text) {
        format!("{}:{}", &found[1], &found[2])
    } else if let Some(found) = NODE.captures(text) {
        format!("{}:{}", &found[2], &found[1])
    } else if let Some(found) = PYTHON.captures(text) {
        let bytes = Some(&found[1]).filter(|bytes| !bytes.is_empty());
        format!("hex:{}", bytes.unwrap_or(PYTHON_DEFAULT_BYTES))
    } else if UUID.is_match(text) {
        "uuid".to_owned()
    } else {
        return None;
    };
    Generate::parse(&spec)
}

/// The link most likely to lead to a value: on a line that says where to get it, else the first.
fn best_link<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let found = || {
        lines
            .iter()
            .filter_map(|line| Some((*line, find_link(line)?)))
    };
    found()
        .find(|(line, _)| WHERE.is_match(line))
        .or_else(|| found().next())
        .map(|(_, link)| link)
}

/// The first `https://` link in a text. Links with a `<placeholder>` in them lead nowhere and are
/// skipped.
pub(super) fn find_link(text: &str) -> Option<&str> {
    let mut rest = text;
    while let Some(at) = rest.find("https://") {
        let tail = &rest[at..];
        let end = tail
            .find(|c: char| c.is_whitespace() || "<>\"'`|)]".contains(c))
            .unwrap_or(tail.len());
        let link = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if link.len() > "https://".len() && !tail[end..].starts_with('<') {
            return Some(link);
        }
        rest = &tail[end..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes(name: &str, lines: &[&str]) -> Notes {
        let block: Vec<Comment<'_>> = lines
            .iter()
            .enumerate()
            .map(|(index, text)| Comment {
                line: index + 1,
                text,
            })
            .collect();
        read(name, &block, None)
    }

    #[test]
    fn finds_the_link_that_leads_to_a_value() {
        let resend = [
            "Required for email login",
            "Get your key here: https://resend.example/keys.",
        ];
        let resend = notes("RESEND_API_KEY", &resend);
        assert_eq!(resend.link.as_deref(), Some("https://resend.example/keys"));
        assert_eq!(
            resend.description.as_deref(),
            Some("Required for email login")
        );
        let see = [
            "@see: https://docs.example.com/a",
            "Create one at https://id.example.com/new",
        ];
        assert_eq!(
            notes("A", &see).link.as_deref(),
            Some("https://id.example.com/new")
        );
        assert_eq!(
            find_link("[form](https://go.example.com/daily) and"),
            Some("https://go.example.com/daily")
        );
        assert_eq!(find_link("https://vercel.example/<TEAM>/settings"), None);
        assert_eq!(find_link("http://localhost:3000"), None);
    }

    #[test]
    fn reads_generator_hints() {
        let cases = [
            (
                "You can use: `openssl rand -base64 24` to generate one",
                Some(Generate::Base64(24)),
            ),
            (
                "Generate with: openssl rand -hex 32",
                Some(Generate::Hex(32)),
            ),
            (
                "node -e \"console.log(require('crypto').randomBytes(32).toString('base64'))\"",
                Some(Generate::Base64(32)),
            ),
            (
                "python -c 'import secrets; print(secrets.token_hex(16))'",
                Some(Generate::Hex(16)),
            ),
            ("secrets.token_urlsafe()", Some(Generate::Hex(32))),
            ("uuidgen", Some(Generate::Uuid)),
            ("must be 32 bytes", None),
        ];
        for (text, expected) in cases {
            assert_eq!(generator(text), expected, "{text}");
        }
    }

    #[test]
    fn reads_whether_a_variable_is_needed() {
        let cases = [
            ("Optional URL to override", Some(false)),
            (
                "Email secret (optional, falls back to NEXTAUTH_SECRET)",
                Some(false),
            ),
            ("Only required if you enable rate limiting", Some(false)),
            ("Not needed for testing", Some(false)),
            ("Timeout in milliseconds; defaults to 30000.", Some(false)),
            ("Project IDs; empty selects nobody.", Some(false)),
            ("The checker URL (the cloud when unset)", Some(false)),
            ("Required.", Some(true)),
            ("The database. This is required!", Some(true)),
            ("Main key (required)", Some(true)),
            (
                "These two are required for the API to start; use a dummy if you don't need Stripe",
                Some(true),
            ),
            ("Not required to start", Some(false)),
            ("Required for Google login", None),
            ("Tinybird is required for analytics", None),
            ("API key", None),
        ];
        for (text, expected) in cases {
            assert_eq!(required(text), expected, "{text}");
        }
    }

    #[test]
    fn disabled_variables_keep_their_own_comments() {
        let langfuse = [
            "You can generate a secret with:",
            "openssl rand -base64 32",
            "AUTH_SECRET=\"\"",
        ];
        assert_eq!(notes("AUTH_URL", &langfuse), Notes::default());
        let own = ["Admins of the instance.", "ADMINS='pro@example.com'"];
        assert_eq!(
            notes("ADMINS", &own).description.as_deref(),
            Some("Admins of the instance.")
        );
    }
}
