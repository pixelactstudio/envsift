//! Masking values for display.
//!
//! envsift never prints a full value. [`mask`] keeps at most the first four and last three
//! characters of long values so people can tell two keys apart, and hides values under twenty
//! characters entirely: seven characters of a password that long would give most of it away.

/// The marker that replaces the hidden part of a value.
pub const MASK: &str = "••••";

/// Values shorter than this are hidden completely.
const MIN_REVEAL_LEN: usize = 20;

/// Masks a value for display, for example `sk_l••••9F2`.
///
/// Control characters (newlines in PEM keys, for example) are dropped from the visible parts.
pub fn mask(value: &str) -> String {
    let chars: Vec<char> = value.chars().filter(|c| !c.is_control()).collect();
    if chars.len() < MIN_REVEAL_LEN {
        return MASK.to_owned();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 3..].iter().collect();
    format!("{head}{MASK}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_long_values() {
        assert_eq!(mask("abcdefghijklmnopq9F2"), "abcd••••9F2");
        assert_eq!(mask("abcdefghijklmnopqrst"), "abcd••••rst");
    }

    #[test]
    fn hides_short_values() {
        assert_eq!(mask(""), MASK);
        assert_eq!(mask("3000"), MASK);
        assert_eq!(mask("abcdefghijklmnop9F2"), MASK);
    }

    #[test]
    fn drops_control_characters() {
        let value = "line one\nline two\nline three";
        let masked = mask(value);
        assert!(!masked.contains('\n'));
        assert_eq!(masked, "line••••ree");
    }
}
