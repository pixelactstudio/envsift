//! Finding names by a few letters: `strkey` finds `STRIPE_SECRET_KEY`.

/// How well a query fits a name. Smaller is better.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Match {
    /// Jumps into the middle of a word.
    loose: usize,
    /// Jumps to the start of a word.
    jumps: usize,
    /// Where the first letter is.
    start: usize,
    length: usize,
    /// Positions of the matched characters.
    pub at: Vec<usize>,
}

/// The items whose text matches every word of `query`, the best first. When a letter always
/// follows the one before it or starts a word somewhere, looser matches are left out: they are
/// only a guess. An empty query keeps everything as it is.
pub fn rank<T>(query: &str, items: impl Iterator<Item = (String, T)>) -> Vec<(Match, T)> {
    let words: Vec<Vec<char>> = query
        .split_whitespace()
        .map(|word| word.chars().map(fold).collect())
        .collect();
    let found = items.filter_map(|(text, item)| Some((find(&words, &text)?, item)));
    let mut found: Vec<(Match, T)> = found.collect();
    if words.is_empty() {
        return found;
    }
    if found.iter().any(|(it, _)| it.loose == 0) {
        found.retain(|(it, _)| it.loose == 0);
    }
    found.sort_by(|(left, _), (right, _)| left.cmp(right));
    found
}

fn find(words: &[Vec<char>], text: &str) -> Option<Match> {
    let text: Vec<char> = text.chars().map(fold).collect();
    let mut all = Match::default();
    for word in words {
        let found = find_word(word, &text)?;
        all.loose += found.loose;
        all.jumps += found.jumps;
        all.start += found.start;
        all.at.extend(found.at);
    }
    all.length = text.len();
    all.at.sort_unstable();
    all.at.dedup();
    Some(all)
}

/// Case does not matter, and `-` or `.` find `_`.
fn fold(c: char) -> char {
    match c {
        '-' | '.' => '_',
        c => c.to_ascii_lowercase(),
    }
}

/// The best positions for the letters of one word.
fn find_word(word: &[char], text: &[char]) -> Option<Match> {
    let starts_word = |at: usize| at == 0 || !text[at - 1].is_alphanumeric();
    // The best way to match the letters so far that ends at each position.
    let mut ways: Vec<Option<Match>> = vec![None; text.len()];
    for (index, letter) in word.iter().enumerate() {
        let mut next = vec![None; text.len()];
        // The best way that ends somewhere before `at`.
        let mut before: Option<&Match> = None;
        for (at, c) in text.iter().enumerate() {
            let follows = at.checked_sub(1).and_then(|last| ways[last].as_ref());
            before = before.into_iter().chain(follows).min();
            if c != letter {
                continue;
            }
            if index == 0 {
                next[at] = Some(Match {
                    start: at,
                    at: vec![at],
                    ..Match::default()
                });
                continue;
            }
            let jump = before.cloned().map(|mut way| {
                if starts_word(at) {
                    way.jumps += 1;
                } else {
                    way.loose += 1;
                }
                way
            });
            let best = follows.cloned().into_iter().chain(jump).min();
            next[at] = best.map(|mut way| {
                way.at.push(at);
                way
            });
        }
        ways = next;
    }
    ways.into_iter().flatten().min()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 4] = [
        "DATABASE_URL",
        "NEXT_PUBLIC_STRIPE_KEY",
        "STRIPE_SECRET_KEY",
        "SHORT_KEY",
    ];

    fn ranked(query: &str) -> Vec<&'static str> {
        let names = NAMES.into_iter().map(|name| (name.to_owned(), name));
        let found = rank(query, names).into_iter();
        found.map(|(_, name)| name).collect()
    }

    fn positions(query: &str, name: &str) -> Vec<usize> {
        let found = rank(query, std::iter::once((name.to_owned(), ())));
        found.into_iter().flat_map(|(found, ())| found.at).collect()
    }

    #[test]
    fn finds_parts_and_first_letters() {
        let stripe = ["STRIPE_SECRET_KEY", "NEXT_PUBLIC_STRIPE_KEY"];
        assert_eq!(ranked("stripe"), stripe);
        assert_eq!(ranked("strkey"), stripe);
        assert_eq!(ranked("npsk"), ["NEXT_PUBLIC_STRIPE_KEY"]);
        assert_eq!(ranked("database-url"), ["DATABASE_URL"]);
        assert_eq!(ranked("key short"), ["SHORT_KEY"]);
        assert_eq!(ranked("zebra"), [""; 0]);
        assert_eq!(ranked(""), NAMES);
    }

    #[test]
    fn guesses_only_when_nothing_fits_well() {
        assert_eq!(ranked("dburl"), ["DATABASE_URL"]);
        // `DATABASE_URL` has a T and an S too, but in the middle of a word.
        let stripe = ["STRIPE_SECRET_KEY", "NEXT_PUBLIC_STRIPE_KEY"];
        assert_eq!(ranked("ts"), stripe);
    }

    #[test]
    fn says_which_letters_matched() {
        assert_eq!(positions("url", "DATABASE_URL"), [9, 10, 11]);
        assert_eq!(positions("dbu", "DB_URL"), [0, 1, 3]);
        assert_eq!(positions("", "DB_URL"), [0; 0]);
    }
}
