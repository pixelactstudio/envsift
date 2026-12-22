//! Env files as programs inside the lock see them: every name, and only values that are plain
//! configuration.
//!
//! That way `envsift scan` and `why` still work inside, and a program that loads the file fails
//! with a value that says why.

use envsift_core::parser::{Entry, parse};
use envsift_core::scrub::is_sensitive;
use envsift_core::writer::format_value;

/// Stands in for a value.
pub const HIDDEN: &str = "hidden-by-envsift";
const HEADER: &str =
    "# EnvSift hides the values. Run a command with the real ones: envsift exec -- <command>\n";

/// `text` without its secrets, its comments and what is no assignment. Without `show_config` no
/// value stays readable.
pub fn without_secrets(text: &str, show_config: bool) -> String {
    let mut copy = HEADER.to_owned();
    for entry in &parse(text).entries {
        copy.push_str(&entry.key);
        copy.push('=');
        if !entry.value.is_empty() {
            let shown = show_config && is_config(entry);
            let value = shown.then(|| format_value(&entry.value)).flatten();
            copy.push_str(value.as_deref().map_or(HIDDEN, String::as_str));
        }
        copy.push('\n');
    }
    copy
}

fn is_config(entry: &Entry) -> bool {
    entry
        .readings()
        .all(|value| !is_sensitive(&entry.key, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_names_and_configuration() {
        let token = format!("sk_{}_{}", "test", "4eC39HqLyjWDarjtT1zdp7dc");
        let text = format!(
            "# old: {token}\nPORT=3000\nSTRIPE_SECRET_KEY={token}\nEMPTY=\n\
             DATABASE_URL=postgres://app:{token}@db/app\nHOME_URL='http://localhost:3000'\n"
        );
        let shown = without_secrets(&text, true);
        let lines: Vec<&str> = shown.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "PORT=3000",
                "STRIPE_SECRET_KEY=hidden-by-envsift",
                "EMPTY=",
                "DATABASE_URL=hidden-by-envsift",
                "HOME_URL=http://localhost:3000",
            ]
        );
        assert!(!shown.contains(&token));

        let closed = without_secrets(&text, false);
        assert!(closed.contains("PORT=hidden-by-envsift"), "{closed}");
        assert!(closed.contains("EMPTY=\n"), "{closed}");
    }

    #[test]
    fn leaves_out_lines_of_a_key() {
        let line = format!("MIIEow{}==", "Bq7Zx1Kd9Pf3Lm5Tn8Rv2Wy4Hc6Js0Gk1Qa3Ue5");
        let text = format!("A=1\n-----BEGIN KEY-----\n{line}\n-----END KEY-----\n");
        let shown = without_secrets(&text, true);
        assert_eq!(shown.lines().skip(1).collect::<Vec<_>>(), ["A=1"]);
        // Its last line can be as short as a name. Names around a key stay.
        for quote in ["", "\""] {
            let text = format!(
                "A=1\nPRIVATE_KEY={quote}-----BEGIN KEY-----\n{line}\nkQ9x==\n\
                 -----END KEY-----{quote}\nB=2\n"
            );
            let shown = without_secrets(&text, true);
            assert!(!shown.contains("kQ9x"), "{shown}");
            assert!(!shown.contains("MIIEow"), "{shown}");
            for name in ["A=1", "PRIVATE_KEY=hidden-by-envsift", "B=2"] {
                assert!(shown.contains(name), "{name}: {shown}");
            }
        }
        // A key without an end hides the rest.
        let shown = without_secrets("PRIVATE_KEY=-----BEGIN KEY-----\nkQ9x==\n", true);
        assert_eq!(shown.lines().count(), 2, "{shown}");
        // What other tools read counts too.
        let shown = without_secrets("API_TOKEN=a#8f3kd92mfk20dkf93kd0\n", true);
        assert!(shown.contains("API_TOKEN=hidden-by-envsift"), "{shown}");
    }
}
