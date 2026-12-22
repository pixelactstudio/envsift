//! "Did you mean" suggestions for misspelled variable names.

use crate::rules::contains_segment;

/// Shorter words with one other letter are usually other words: `APP` and `API`.
const LONG_WORD: usize = 5;

/// Shortest word that can miss a letter: `KEYS` and `KEY`, but not `IDS` and `ID`.
const SHORTEST_WORD: usize = 3;

/// Edit distance between two strings, counted in characters.
pub fn levenshtein(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for (row, left_char) in left.chars().enumerate() {
        current[0] = row + 1;
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != *right_char);
            let insertion = current[column] + 1;
            let deletion = previous[column + 1] + 1;
            current[column + 1] = substitution.min(insertion).min(deletion);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

/// Candidates that look like a misspelling of `name`, closest first, at most `limit`.
///
/// Names are compared without case. A candidate matches when its edit distance is at most a
/// quarter of the name's length (between 1 and 3), when it has the name in it, or when it is one
/// of the words of the name.
pub fn suggestions<'a, I>(name: &str, candidates: I, limit: usize) -> Vec<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    let wanted = name.to_ascii_uppercase();
    let allowed = (wanted.chars().count() / 4).clamp(1, 3);
    let mut scored: Vec<(usize, &'a str)> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let upper = candidate.to_ascii_uppercase();
            if upper == wanted {
                return None;
            }
            let distance = levenshtein(&wanted, &upper);
            let contains = upper.len() >= 4
                && wanted.len() >= 4
                && (upper.contains(&wanted) || contains_segment(&wanted, &upper));
            (distance <= allowed || contains).then_some((distance, candidate))
        })
        .collect();
    scored.sort_unstable();
    scored.dedup();
    scored
        .into_iter()
        .take(limit)
        .map(|(_, candidate)| candidate)
        .collect()
}

/// Whether `name` is probably a misspelling of `meant`: other underscores or another case, or
/// one word with a letter too many, a letter too few, two letters swapped or, in a long word, a
/// wrong letter. Stricter than [`suggestions`], for changes and not only for hints.
pub fn is_misspelling(name: &str, meant: &str) -> bool {
    if name == meant {
        return false;
    }
    let (name, meant) = (name.to_ascii_uppercase(), meant.to_ascii_uppercase());
    if name.replace('_', "") == meant.replace('_', "") {
        return true;
    }
    if name.matches('_').count() != meant.matches('_').count() {
        return false;
    }
    let words = name.split('_').zip(meant.split('_'));
    let mut others = words.filter(|(word, meant)| word != meant);
    let first = others.next();
    others.next().is_none() && first.is_some_and(|(word, meant)| is_typo(word, meant))
}

fn is_typo(word: &str, meant: &str) -> bool {
    let has_digit = |text: &str| text.bytes().any(|byte| byte.is_ascii_digit());
    if has_digit(word) || has_digit(meant) {
        // `KEY1` and `KEY2` are two names.
        return false;
    }
    let is_one_off = levenshtein(word, meant) == 1;
    if word.len() == meant.len() {
        (is_one_off && word.len() >= LONG_WORD) || is_swapped(word, meant)
    } else {
        is_one_off && word.len().min(meant.len()) >= SHORTEST_WORD
    }
}

/// Whether two words of the same length only differ in two neighbours that changed places.
fn is_swapped(word: &str, meant: &str) -> bool {
    let (word, meant) = (word.as_bytes(), meant.as_bytes());
    let mut others = (0..word.len()).filter(|&at| word[at] != meant[at]);
    match (others.next(), others.next(), others.next()) {
        (Some(first), Some(second), None) => {
            second == first + 1 && word[first] == meant[second] && word[second] == meant[first]
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_edit_distance() {
        assert_eq!(levenshtein("", ""), 0);
        assert_eq!(levenshtein("abc", ""), 3);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("STRIPE_KEY", "STRIPE_KEY"), 0);
        assert_eq!(levenshtein("é", "e"), 1);
    }

    #[test]
    fn suggests_close_names() {
        let names = [
            "STRIPE_SECRET_KEY",
            "STRIPE_WEBHOOK_SECRET",
            "DATABASE_URL",
            "DATABASE_URL_UNPOOLED",
        ];
        let found = suggestions("STRIPE_SECERT_KEY", names, 3);
        assert_eq!(found, ["STRIPE_SECRET_KEY"]);
        let found = suggestions("database_url", names, 3);
        assert_eq!(found, ["DATABASE_URL_UNPOOLED"]);
        let found = suggestions("DATABASE", names, 1);
        assert_eq!(found, ["DATABASE_URL"]);
        assert_eq!(suggestions("UNRELATED", names, 3), Vec::<&str>::new());
    }

    #[test]
    fn a_short_name_inside_a_word_is_not_close() {
        let names = ["CERT", "NEXTAUTH_SECRET", "NEXTAUTH"];
        let found = suggestions("NEXTAUTH_SECERT", names, 3);
        assert_eq!(found, ["NEXTAUTH_SECRET", "NEXTAUTH"]);
    }

    #[test]
    fn tells_misspelled_names_from_other_names() {
        for (name, meant) in [
            ("DATABSE_URL", "DATABASE_URL"),
            ("DATABASEURL", "DATABASE_URL"),
            ("database_url", "DATABASE_URL"),
            ("STRIPE_SECERT_KEY", "STRIPE_SECRET_KEY"),
            ("STRIPE_SECRAT_KEY", "STRIPE_SECRET_KEY"),
            ("TRUSTED_ORIGIN", "TRUSTED_ORIGINS"),
        ] {
            assert!(is_misspelling(name, meant), "{name}");
        }
        for (name, meant) in [
            ("DATABASE_URL", "DATABASE_URL"),
            ("POSTGRES_PRISMA_HOST", "POSTGRES_PRISMA_PORT"),
            ("APP_URL", "API_URL"),
            ("S3_KEY", "S2_KEY"),
            ("WORKER_KEY1", "WORKER_KEY"),
            ("DATABASE_URL", "DATABASE_URL_UNPOOLED"),
            ("SECERT_DATABSE", "SECRET_DATABASE"),
        ] {
            assert!(!is_misspelling(name, meant), "{name}");
        }
    }
}
