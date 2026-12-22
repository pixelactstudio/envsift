//! Env reads in shell scripts and Dockerfiles.
//!
//! A shell has one kind of variable, so the work is to tell what comes from outside from what the
//! script sets itself.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::UsageContext::{Build, Config, Unknown};
use super::extract::{Group, Hit, apply, is_upper_name, patterns};
use crate::text::{indent, is_env_name};

/// Variables that the shell or the OS sets.
const BUILTINS: &[&str] = &[
    "BASH",
    "BASHPID",
    "BASH_ENV",
    "BASH_REMATCH",
    "BASH_SOURCE",
    "BASH_VERSION",
    "COLUMNS",
    "DIRSTACK",
    "DISPLAY",
    "EDITOR",
    "EUID",
    "FUNCNAME",
    "GROUPS",
    "HOME",
    "HOSTNAME",
    "HOSTTYPE",
    "IFS",
    "LANG",
    "LC_ALL",
    "LINENO",
    "LINES",
    "LOGNAME",
    "MACHTYPE",
    "OLDPWD",
    "OPTARG",
    "OPTIND",
    "OSTYPE",
    "PAGER",
    "PATH",
    "PIPESTATUS",
    "PPID",
    "PS1",
    "PS2",
    "PS4",
    "PWD",
    "RANDOM",
    "REPLY",
    "SECONDS",
    "SHELL",
    "SHLVL",
    "TERM",
    "TMPDIR",
    "UID",
    "USER",
];

/// Build arguments that Docker sets itself.
const DOCKER_BUILTINS: &[&str] = &[
    "BUILDARCH",
    "BUILDOS",
    "BUILDPLATFORM",
    "BUILDVARIANT",
    "TARGETARCH",
    "TARGETOS",
    "TARGETPLATFORM",
    "TARGETSTAGE",
    "TARGETVARIANT",
];

/// Upper-case `$VAR` reads that get their value from outside the script.
pub(super) fn shell(text: &str, hits: &mut Vec<Hit>) {
    let reads = reads(text).into_iter();
    hits.extend(reads.map(|(name, offset)| Hit::new(name, offset, Unknown)));
}

/// `ARG` (build), `ENV` keys (config) and references to anything not declared in the file.
pub(super) fn dockerfile(text: &str, hits: &mut Vec<Hit>) {
    let mut declared = Vec::new();
    apply(Group::DockerArg, text, &mut declared);
    for compiled in patterns(Group::DockerEnv) {
        for captures in compiled.regex.captures_iter(text) {
            let Some(body) = captures.get(1) else {
                continue;
            };
            let mut pairs = Vec::new();
            apply(Group::DockerEnvPair, body.as_str(), &mut pairs);
            let legacy = body.as_str().split_whitespace().next().unwrap_or_default();
            if pairs.is_empty() && !legacy.contains('=') {
                pairs.push(Hit::new(legacy, 0, Config));
            }
            for pair in pairs {
                let offset = body.start() + pair.offset;
                declared.push(Hit { offset, ..pair });
            }
        }
    }
    let is_builtin = |name: &str| BUILTINS.contains(&name) || DOCKER_BUILTINS.contains(&name);
    declared.retain(|hit| !is_builtin(&hit.name));
    let names: HashSet<&str> = declared.iter().map(|hit| hit.name.as_str()).collect();
    for (name, offset) in reads(text) {
        if !names.contains(name) && !is_builtin(name) {
            hits.push(Hit::new(name, offset, Build));
        }
    }
    hits.extend(declared);
}

/// Names and offsets of the variables a script reads but does not set. One that it sets too
/// counts when it is read before that, as in `PORT="${PORT:-3000}"`.
fn reads(text: &str) -> Vec<(&str, usize)> {
    let assigned = assignments(text);
    let functions = functions(text);
    let mut found = Vec::new();
    for compiled in patterns(Group::ShellRef) {
        for captures in compiled.regex.captures_iter(text) {
            let (Some(whole), Some(name)) = (captures.get(0), captures.get(1)) else {
                continue;
            };
            let at = name.start();
            let is_own = assigned.get(name.as_str()).is_some_and(|&first| {
                // Functions run after the lines below them.
                let is_early = at < first && !functions.iter().any(|body| body.contains(&at));
                !is_early && !is_own_default(text, first + name.len(), at)
            });
            if is_upper_name(name.as_str())
                && !BUILTINS.contains(&name.as_str())
                && !is_own
                && is_expanded(text, whole.start(), name.end())
            {
                found.push((name.as_str(), at));
            }
        }
    }
    found
}

/// Whether the read at `at` is part of the value that is assigned at `equals`.
fn is_own_default(text: &str, equals: usize, at: usize) -> bool {
    let value = text.get(equals..at).and_then(|text| text.strip_prefix('='));
    value.is_some_and(|value| {
        let is_one_word = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => !value[1..].contains(quote),
            _ => value.starts_with("$(") || !value.contains(char::is_whitespace),
        };
        is_one_word && !value.contains('\n')
    })
}

/// Whether the shell expands the reference from `start` to the end of its name. It does not in
/// `\$NAME` and in single quotes, and `$ENV{NAME}` or `${JSON.stringify(x)}` are other languages.
fn is_expanded(text: &str, start: usize, end: usize) -> bool {
    let next = text.as_bytes().get(end).copied().unwrap_or(b'\n');
    let fits = if text[start..end].contains('{') {
        b"}:-+?=#%/^,[@*".contains(&next)
    } else {
        next != b'{'
    };
    fits && !text[..start].ends_with(['\\', '$']) && !is_in_single_quotes(text, start)
}

/// Whether `at` is inside single quotes that open and close on its line, unless they hold a
/// script or a template for another command.
fn is_in_single_quotes(text: &str, at: usize) -> bool {
    let from = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let rest = text[at..].lines().next().unwrap_or_default();
    let before = &text[from..at];
    let runs_it = ["envsubst", " -c ", "trap ", "eval "];
    if runs_it.iter().any(|word| before.contains(word)) {
        return false;
    }
    let mut quote = None;
    let mut chars = before.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None | Some('"'), '\\') => {
                chars.next();
            }
            _ => {}
        }
    }
    quote == Some('\'') && rest.contains('\'')
}

/// Where the script sets each variable first.
fn assignments(text: &str) -> HashMap<&str, usize> {
    let mut first: HashMap<&str, usize> = HashMap::new();
    let mut add = |name, at| {
        let known = first.entry(name).or_insert(at);
        *known = at.min(*known);
    };
    for compiled in patterns(Group::ShellAssign) {
        for captures in compiled.regex.captures_iter(text) {
            if let Some(name) = captures.get(1) {
                add(name.as_str(), name.start());
            }
        }
    }
    for compiled in patterns(Group::ShellNames) {
        for captures in compiled.regex.captures_iter(text) {
            let Some(arguments) = captures.get(1) else {
                continue;
            };
            // Every second piece is quoted, such as a prompt.
            let pieces = arguments.as_str().split(['"', '\'']).step_by(2);
            for name in pieces.flat_map(str::split_whitespace) {
                if is_env_name(name) {
                    add(name, arguments.start());
                }
            }
        }
    }
    first
}

/// The bodies of functions.
fn functions(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim();
        match open {
            Some((start, level)) if content == "}" && indent(line) == level => {
                found.push(start..offset);
                open = None;
            }
            None if content.ends_with('{')
                && (content.contains("()") || content.starts_with("function ")) =>
            {
                open = Some((offset, indent(line)));
            }
            _ => {}
        }
        offset += line.len();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<&str> {
        let mut names: Vec<&str> = reads(text).into_iter().map(|(name, _)| name).collect();
        names.dedup();
        names
    }

    #[test]
    fn tells_own_variables_from_the_env() {
        let cases = [
            ("echo $A ${B:-x} \"$C\"", "A B C"),
            ("A=1\necho $A", ""),
            ("x=1; A=2 && echo $A", ""),
            ("local A B=2 C\necho $A $B $C", ""),
            ("A=\"${A:-x y}\"\necho $A", "A"),
            ("A=$(trim \"$A\")", "A"),
            ("export A=$A", "A"),
            ("local A=$1 B=$A", ""),
            ("docker run -e A=$A", "A"),
            ("if [ \"$A\" = x ]; then\n  export A=y\nfi", "A"),
            ("log() {\n  echo $A\n}\nA=1\nlog", ""),
            ("for A in x y; do echo $A; done", ""),
            ("read -r -p \"Type A $B\" C\necho $C", "B"),
            ("while IFS= read -r A; do echo $A; done", ""),
            ("read -r -d '' A <<'EOF' || true\nEOF\necho $A", ""),
            ("printf -v A x; mapfile -t B <f; echo $A ${B[@]}", ""),
            ("A+=(-e x)\necho ${A[@]}", ""),
        ];
        for (text, expected) in cases {
            let expected: Vec<&str> = expected.split_whitespace().collect();
            assert_eq!(names(text), expected, "{text}");
        }
    }

    #[test]
    fn leaves_out_what_the_shell_does_not_expand() {
        let nothing = [
            "echo \\$A",
            "awk '{ print $A }'",
            "perl -pe 's|x|$ENV{A}|' f",
            "node -e \"x = ${JSON.stringify(y)}\"",
            "echo $lower $HOME ${BASH_REMATCH[1]}",
        ];
        for text in nothing {
            assert_eq!(names(text), [] as [&str; 0], "{text}");
        }
        assert_eq!(names("envsubst '$A $B' < in"), ["A", "B"]);
        assert_eq!(names("bash -c 'echo $A'"), ["A"]);
        assert_eq!(names("echo \"it's $A\" 'x'"), ["A"]);
    }

    #[test]
    fn reads_dockerfiles() {
        let text = "ARG TARGETARCH\nARG A=1\nENV B=1 \\\n    C=2\nENV PATH=/x:$PATH\n\
                    RUN V=1 && echo $V $A $D ${TARGETARCH}\n";
        let mut hits = Vec::new();
        dockerfile(text, &mut hits);
        hits.sort_by_key(|hit| hit.offset);
        let names: Vec<&str> = hits.iter().map(|hit| hit.name.as_str()).collect();
        assert_eq!(names, ["A", "B", "C", "D"]);
    }
}
