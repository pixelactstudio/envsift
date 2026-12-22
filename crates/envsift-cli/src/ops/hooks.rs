//! The marked block `envsift guard install` adds to git hook scripts.
//!
//! Existing hooks are never replaced: the block goes right after the shebang line, so it runs
//! before anything that might `exit 0`, and `uninstall` removes exactly the lines between the
//! markers.

/// First line of the block.
pub const BEGIN_MARKER: &str = "# >>> envsift guard >>>";

/// Last line of the block.
pub const END_MARKER: &str = "# <<< envsift guard <<<";

/// Shebang for hook files envsift creates.
pub const SHEBANG: &str = "#!/bin/sh";

/// The hooks envsift installs, by git's names.
pub const HOOK_NAMES: [&str; 5] = [
    "pre-commit",
    "commit-msg",
    "pre-push",
    "post-merge",
    "post-checkout",
];

/// What `pre-push` runs. Git gives the refs on stdin, so they are read once and put back for
/// what follows in the hook, such as git-lfs.
const PRE_PUSH: &str = concat!(
    "envsift_refs=$(cat)\n",
    "  printf '%s\\n' \"$envsift_refs\" | envsift guard run pre-push \"$@\" || exit $?\n",
    "  if [ -n \"$envsift_refs\" ]; then\n",
    "    exec <<ENVSIFT_REFS\n",
    "$envsift_refs\n",
    "ENVSIFT_REFS\n",
    "  fi",
);

/// What installing into one hook file does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// No hook existed; this is the new file.
    Create(String),
    /// A hook existed; this is it with the block added.
    Chain(String),
    /// An older block was replaced.
    Update(String),
    /// The block is already there.
    Unchanged,
    /// The hook is not a shell script, so it cannot be edited safely.
    NotShell,
}

/// The block for one hook. The ones that check stop git when the check fails; the others only
/// print.
pub fn block(hook: &str) -> String {
    let run = match hook {
        "pre-commit" => format!("envsift guard run {hook} || exit $?"),
        "commit-msg" => format!("envsift guard run {hook} \"$1\" || exit $?"),
        "pre-push" => PRE_PUSH.to_owned(),
        _ => format!("envsift guard run {hook} \"$@\""),
    };
    let skip = format!("echo \"envsift guard: envsift is not on PATH; skipped {hook}\" >&2");
    format!(
        "{BEGIN_MARKER}\nif command -v envsift >/dev/null 2>&1; then\n  {run}\nelse\n  {skip}\nfi\n\
         {END_MARKER}\n"
    )
}

/// Adds or refreshes the block in a hook file's text (`None` when there is no file).
pub fn install(existing: Option<&str>, hook: &str) -> Install {
    let block = block(hook);
    let Some(text) = existing else {
        return Install::Create(format!("{SHEBANG}\n{block}"));
    };
    if let Some(without) = remove(text) {
        let refreshed = insert(&without, &block);
        if refreshed == text {
            return Install::Unchanged;
        }
        return Install::Update(refreshed);
    }
    if !is_shell(text) {
        return Install::NotShell;
    }
    Install::Chain(insert(text, &block))
}

/// The text without the block, or `None` when the block is not there.
pub fn remove(text: &str) -> Option<String> {
    let start = text.find(BEGIN_MARKER)?;
    let end_marker = start + text[start..].find(END_MARKER)?;
    let mut end = end_marker + END_MARKER.len();
    if text[end..].starts_with("\r\n") {
        end += 2;
    } else if text[end..].starts_with('\n') {
        end += 1;
    }
    Some(format!("{}{}", &text[..start], &text[end..]))
}

/// Whether a hook file has nothing left but a shebang and blank lines.
pub fn is_empty_hook(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with("#!"))
}

/// Shell scripts: no shebang (husky 9 hooks are sourced by sh) or an `sh`-family interpreter.
fn is_shell(text: &str) -> bool {
    let Some(shebang) = text.lines().next().and_then(|line| line.strip_prefix("#!")) else {
        return true;
    };
    let words: Vec<&str> = shebang.split_whitespace().collect();
    let program = match words.as_slice() {
        [env, program, ..] if env.ends_with("/env") => *program,
        [interpreter, ..] => *interpreter,
        [] => return false,
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
}

/// Puts the block after the shebang line, or at the top when there is none.
fn insert(text: &str, block: &str) -> String {
    if text.starts_with("#!") {
        let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
        return format!("{first}\n{block}{rest}");
    }
    format!("{block}{text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_new_hook() {
        let Install::Create(text) = install(None, "pre-commit") else {
            panic!("expected a new hook");
        };
        assert!(text.starts_with("#!/bin/sh\n# >>> envsift guard >>>\n"));
        assert!(text.contains("envsift guard run pre-commit || exit $?"));
        assert!(text.ends_with("# <<< envsift guard <<<\n"));
    }

    #[test]
    fn chains_after_the_shebang_and_removes_cleanly() {
        let existing = "#!/usr/bin/env bash\nnpm test\nexit 0\n";
        let Install::Chain(text) = install(Some(existing), "post-merge") else {
            panic!("expected a chained hook");
        };
        let head = "#!/usr/bin/env bash\n# >>> envsift guard >>>\n";
        assert!(text.starts_with(head));
        let tail = "# <<< envsift guard <<<\nnpm test\nexit 0\n";
        assert!(text.ends_with(tail));
        assert_eq!(install(Some(&text), "post-merge"), Install::Unchanged);
        assert_eq!(remove(&text).as_deref(), Some(existing));
        assert_eq!(remove(existing), None);
    }

    #[test]
    fn gives_the_pushed_refs_back_to_the_rest_of_the_hook() {
        let existing = "#!/bin/sh\ngit lfs pre-push \"$@\"\n";
        let Install::Chain(text) = install(Some(existing), "pre-push") else {
            panic!("expected a chained hook");
        };
        assert!(text.contains("envsift_refs=$(cat)"), "{text}");
        assert!(text.contains("\n$envsift_refs\nENVSIFT_REFS\n"), "{text}");
        assert_eq!(remove(&text).as_deref(), Some(existing));
    }

    #[test]
    fn chains_husky_hooks_without_a_shebang() {
        let Install::Chain(text) = install(Some("npx lint-staged\n"), "pre-commit") else {
            panic!("expected a chained hook");
        };
        assert!(text.starts_with(BEGIN_MARKER));
        assert!(text.ends_with("npx lint-staged\n"));
    }

    #[test]
    fn refuses_other_interpreters() {
        let python = "#!/usr/bin/env python3\nprint('hi')\n";
        assert_eq!(install(Some(python), "pre-commit"), Install::NotShell);
        let node = "#!/usr/bin/node\n";
        assert_eq!(install(Some(node), "pre-commit"), Install::NotShell);
    }

    #[test]
    fn updates_an_old_block() {
        let old = format!("#!/bin/sh\n{BEGIN_MARKER}\nold\n{END_MARKER}\necho hi\n");
        let Install::Update(text) = install(Some(&old), "pre-commit") else {
            panic!("expected an update");
        };
        assert!(!text.contains("\nold\n"));
        assert!(text.ends_with("echo hi\n"));
    }

    #[test]
    fn detects_empty_hooks() {
        assert!(is_empty_hook("#!/bin/sh\n\n"));
        assert!(!is_empty_hook("#!/bin/sh\necho hi\n"));
    }
}
