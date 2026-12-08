//! Unified diffs of small text files, for previews before envsift changes a file.

use std::fmt::Write as _;

/// Lines of context around each change.
const CONTEXT: usize = 3;
/// Above this many line pairs the diff replaces the whole file instead of aligning lines.
const MAX_CELLS: usize = 4_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

/// A unified diff from `before` (`None` for a new file) to `after`, with `a/` and `b/` prefixes
/// on `path`. Empty when nothing changed.
pub fn unified(path: &str, before: Option<&str>, after: &str) -> String {
    let old: Vec<&str> = before
        .map(|text| text.lines().collect())
        .unwrap_or_default();
    let new: Vec<&str> = after.lines().collect();
    let ops = edit_script(&old, &new);
    if ops.iter().all(|(op, _)| *op == Op::Equal) {
        return String::new();
    }

    let mut text = String::new();
    let old_name = if before.is_some() {
        format!("a/{path}")
    } else {
        "/dev/null".to_owned()
    };
    let _ = writeln!(text, "--- {old_name}");
    let _ = writeln!(text, "+++ b/{path}");

    // Line numbers before each op.
    let mut old_line = Vec::with_capacity(ops.len());
    let mut new_line = Vec::with_capacity(ops.len());
    let (mut old_count, mut new_count) = (0, 0);
    for (op, _) in &ops {
        old_line.push(old_count);
        new_line.push(new_count);
        match op {
            Op::Equal => {
                old_count += 1;
                new_count += 1;
            }
            Op::Delete => old_count += 1,
            Op::Insert => new_count += 1,
        }
    }

    for (start, end) in hunks(&ops) {
        let range = &ops[start..=end];
        let old_len = range.iter().filter(|(op, _)| *op != Op::Insert).count();
        let new_len = range.iter().filter(|(op, _)| *op != Op::Delete).count();
        let old_start = old_line[start] + usize::from(old_len > 0);
        let new_start = new_line[start] + usize::from(new_len > 0);
        let _ = writeln!(text, "@@ -{old_start},{old_len} +{new_start},{new_len} @@");
        for (op, line) in range {
            let marker = match op {
                Op::Equal => ' ',
                Op::Delete => '-',
                Op::Insert => '+',
            };
            let _ = writeln!(text, "{marker}{line}");
        }
    }
    text
}

/// Ranges of ops (inclusive) that make up each hunk.
fn hunks(ops: &[(Op, &str)]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (index, (op, _)) in ops.iter().enumerate() {
        if *op == Op::Equal {
            continue;
        }
        let start = index.saturating_sub(CONTEXT);
        let end = (index + CONTEXT).min(ops.len() - 1);
        match ranges.last_mut() {
            Some(last) if start <= last.1 + 1 => last.1 = end,
            _ => ranges.push((start, end)),
        }
    }
    ranges
}

/// Aligns two line lists with a longest common subsequence.
fn edit_script<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Op, &'a str)> {
    let (rows, columns) = (old.len(), new.len());
    if rows.saturating_mul(columns) > MAX_CELLS {
        let mut ops: Vec<(Op, &str)> = old.iter().map(|line| (Op::Delete, *line)).collect();
        ops.extend(new.iter().map(|line| (Op::Insert, *line)));
        return ops;
    }
    let width = columns + 1;
    // lengths[i * width + j]: LCS length of old[i..] and new[j..].
    let mut lengths = vec![0usize; (rows + 1) * width];
    for i in (0..rows).rev() {
        for j in (0..columns).rev() {
            lengths[i * width + j] = if old[i] == new[j] {
                lengths[(i + 1) * width + j + 1] + 1
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(rows + columns);
    let (mut i, mut j) = (0, 0);
    while i < rows && j < columns {
        if old[i] == new[j] {
            ops.push((Op::Equal, old[i]));
            i += 1;
            j += 1;
        } else if lengths[(i + 1) * width + j] >= lengths[i * width + j + 1] {
            ops.push((Op::Delete, old[i]));
            i += 1;
        } else {
            ops.push((Op::Insert, new[j]));
            j += 1;
        }
    }
    ops.extend(old[i..].iter().map(|line| (Op::Delete, *line)));
    ops.extend(new[j..].iter().map(|line| (Op::Insert, *line)));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_new_files() {
        let diff = unified("AGENTS.md", None, "a\nb\n");
        assert_eq!(
            diff,
            "--- /dev/null\n+++ b/AGENTS.md\n@@ -0,0 +1,2 @@\n+a\n+b\n"
        );
    }

    #[test]
    fn diffs_changes_with_context() {
        let before = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let after = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n";
        let diff = unified("f", Some(before), after);
        assert_eq!(
            diff,
            "--- a/f\n+++ b/f\n@@ -8,3 +8,4 @@\n 8\n 9\n 10\n+11\n"
        );

        let after = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n";
        let diff = unified("f", Some(before), after);
        let hunks: Vec<&str> = diff.lines().filter(|line| line.starts_with("@@")).collect();
        assert_eq!(hunks, ["@@ -1,3 +1,4 @@", "@@ -7,4 +8,4 @@"]);
        assert!(diff.contains("-10\n+ten\n"), "{diff}");
    }

    #[test]
    fn empty_when_unchanged() {
        assert_eq!(unified("f", Some("a\n"), "a\n"), "");
    }
}
