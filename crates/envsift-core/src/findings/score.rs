//! The score from 0 to 100, and what each point was lost for.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use super::{Finding, FindingKind, plural};
use crate::report::{Loss, Score};
use crate::rules::Severity;

/// How many names there are, to tell which part of them a problem is about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// Names the code reads and people have to set.
    pub read: usize,
    /// Names the templates list.
    pub listed: usize,
}

/// The score that `findings` leave of 100, with what each kind of problem costs.
///
/// Names that a list lacks cost their share: with 5 of 50 names missing, one of the 10 points
/// that the list is worth. Everything else costs most for the first finding and less for every
/// further one, up to a limit, so that no single kind of problem hides all others.
pub fn score<'a>(findings: impl IntoIterator<Item = &'a Finding>, totals: Totals) -> Score {
    let mut groups: BTreeMap<(Severity, FindingKind), Vec<&Finding>> = BTreeMap::new();
    for finding in findings {
        let key = (finding.severity, finding.kind);
        groups.entry(key).or_default().push(finding);
    }
    let mut losses: Vec<Loss> = groups
        .into_iter()
        .filter(|((severity, _), _)| *severity != Severity::Info)
        .map(|((severity, kind), findings)| {
            let count = subjects(&findings).len();
            Loss {
                kind,
                severity,
                points: points(kind, severity, count, totals),
                title: loss_title(kind, severity, count),
                findings: findings.iter().map(|finding| finding.id.clone()).collect(),
                command: common_command(&findings),
            }
        })
        .collect();
    losses.sort_by_key(|loss| (Reverse(loss.points), loss.severity));
    let points: u32 = losses.iter().map(|loss| u32::from(loss.points)).sum();
    let value = u8::try_from(100_u32.saturating_sub(points)).unwrap_or(0);
    let mut score = Score::from_value(value);
    score.losses = losses;
    score
}

/// The names the findings are about, or their ids when they are about files or lines. The same
/// name in several files counts once.
fn subjects<'a>(findings: &[&'a Finding]) -> BTreeSet<&'a str> {
    let mut subjects = BTreeSet::new();
    for finding in findings {
        if finding.kind == FindingKind::MissingInExample && finding.variable.is_none() {
            subjects.extend(finding.variables.iter().map(String::as_str));
        } else {
            subjects.insert(finding.variable.as_ref().unwrap_or(&finding.id).as_str());
        }
    }
    subjects
}

/// What `count` problems of one kind cost.
fn points(kind: FindingKind, severity: Severity, count: usize, totals: Totals) -> u8 {
    let share = |most: usize, all: usize| (most * count).div_ceil(all.max(count).max(1));
    let points = match kind {
        FindingKind::MissingInExample | FindingKind::MissingInTurbo => share(10, totals.read),
        FindingKind::Unused => share(5, totals.listed),
        _ => {
            let (first, next, most) = match severity {
                Severity::Critical => (40, 15, 70),
                Severity::High => (15, 5, 30),
                Severity::Medium => (6, 2, 15),
                Severity::Low => (2, 1, 10),
                Severity::Info => (0, 0, 0),
            };
            (first + next * count.saturating_sub(1)).min(most)
        }
    };
    u8::try_from(points).unwrap_or(100)
}

/// The command that solves all of them. Without one, each finding says what to do.
fn common_command(findings: &[&Finding]) -> Option<String> {
    let first = findings.first()?.command.as_ref()?;
    let is_same = |finding: &&Finding| finding.command.as_ref() == Some(first);
    if findings.iter().all(is_same) {
        return Some(first.clone());
    }
    let is_setup = first.starts_with("envsift setup --app");
    is_setup.then(|| "envsift setup".to_owned())
}

/// `3 names in no example file`.
fn loss_title(kind: FindingKind, severity: Severity, count: usize) -> String {
    let (noun, rest) = match kind {
        FindingKind::MissingInExample => ("name", "in no example file"),
        FindingKind::Unused => ("name", "in example files that nothing reads"),
        FindingKind::PublicSecret => ("secret", "with a public prefix"),
        FindingKind::SameSecretAcrossEnvs => ("secret", "shared by development and production"),
        FindingKind::WeakValue => ("secret", "with a placeholder value"),
        FindingKind::Expiring if severity == Severity::High => ("secret", "past its expiry date"),
        FindingKind::Expiring => ("secret", "about to expire"),
        FindingKind::DuplicateKey => ("name", "set more than once in one file"),
        FindingKind::CommittedEnvFile if severity <= Severity::High => {
            ("env file", "with secrets in git")
        }
        FindingKind::CommittedEnvFile => ("env file", "not ignored by git"),
        FindingKind::InvalidLine => ("line", "that cannot be read"),
        FindingKind::LiveKeyInDev => ("live key", "in development files"),
        FindingKind::Exposed => ("secret", "exposed on this machine"),
        FindingKind::TraceUnexpectedRead => ("read", "that nobody allowed"),
        FindingKind::NeededNotSet => ("name", "without a value that the code needs"),
        FindingKind::Misspelled => ("name", "with a probable typo"),
        FindingKind::MissingInTurbo => ("name", "not in turbo.json"),
    };
    format!("{} {rest}", plural(count, noun))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Grade;

    const TOTALS: Totals = Totals {
        read: 50,
        listed: 20,
    };

    fn finding(kind: FindingKind, severity: Severity, name: &str) -> Finding {
        Finding::new(kind, severity, String::new(), String::new()).variable(name)
    }

    fn many(kind: FindingKind, severity: Severity, count: usize) -> Vec<Finding> {
        let names = (0..count).map(|index| format!("NAME_{index}"));
        names.map(|name| finding(kind, severity, &name)).collect()
    }

    #[test]
    fn every_lost_point_has_a_reason() {
        let mut findings = many(FindingKind::PublicSecret, Severity::Critical, 1);
        findings.extend(many(FindingKind::WeakValue, Severity::Low, 2));
        findings.extend(many(FindingKind::Unused, Severity::Info, 40));
        let missing = many(FindingKind::MissingInExample, Severity::Low, 5);
        let command = "envsift fix --only example";
        findings.extend(missing.into_iter().map(|it| it.command(command)));
        let score = score(&findings, TOTALS);
        assert_eq!(score.value, 100 - 40 - 3 - 1);
        assert_eq!(score.grade, Grade::D);
        let losses = score.losses.iter();
        let losses: Vec<(u8, &str)> = losses.map(|it| (it.points, it.title.as_str())).collect();
        let expected = [
            (40, "1 secret with a public prefix"),
            (3, "2 secrets with a placeholder value"),
            (1, "5 names in no example file"),
        ];
        assert_eq!(losses, expected);
        assert_eq!(score.losses[0].findings, ["public-secret:NAME_0"]);
        assert_eq!(score.losses[0].command, None);
        assert_eq!(score.losses[2].command.as_deref(), Some(command));
    }

    #[test]
    fn nothing_wrong_is_a_full_score() {
        let score = score(&[], Totals::default());
        assert_eq!((score.value, score.grade), (100, Grade::A));
        assert_eq!(score.losses.len(), 0);
    }

    /// Fixing one more thing never costs points, and a long list of one kind leaves room.
    #[test]
    fn a_fix_never_makes_it_worse() {
        for (kind, severity) in [
            (FindingKind::MissingInExample, Severity::Low),
            (FindingKind::MissingInTurbo, Severity::Low),
            (FindingKind::Unused, Severity::Low),
            (FindingKind::NeededNotSet, Severity::Medium),
            (FindingKind::LiveKeyInDev, Severity::High),
            (FindingKind::PublicSecret, Severity::Critical),
        ] {
            let findings = many(kind, severity, 60);
            let values = (0..=60).map(|count| score(&findings[..count], TOTALS).value);
            let values: Vec<u8> = values.collect();
            assert!(values.is_sorted_by(|before, after| before >= after));
            assert!(values[1] < 100, "{kind:?}");
            assert!(values[60] >= 30, "{kind:?}");
        }
    }

    #[test]
    fn a_name_in_two_files_counts_once() {
        let first = finding(FindingKind::WeakValue, Severity::Low, "KEY").file(".env");
        let second = finding(FindingKind::WeakValue, Severity::Low, "KEY").file(".env.local");
        let score = score(&[first, second], TOTALS);
        assert_eq!(score.losses[0].title, "1 secret with a placeholder value");
        assert_eq!(score.losses[0].findings.len(), 2);
    }

    #[test]
    fn one_finding_can_be_about_many_names() {
        let kind = FindingKind::MissingInExample;
        let mut finding = Finding::new(kind, Severity::Low, String::new(), String::new());
        finding.variables = (0..50).map(|index| format!("NAME_{index}")).collect();
        let score = score(&[finding], TOTALS);
        assert_eq!(score.value, 90);
        assert_eq!(score.losses[0].title, "50 names in no example file");
    }
}
