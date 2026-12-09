//! "Did you mean" suggestions for misspelled variable names.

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
/// quarter of the name's length (between 1 and 3), or when one name contains the other.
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
                && (upper.contains(&wanted) || wanted.contains(&upper));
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
}
