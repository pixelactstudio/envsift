//! `envsift panic`: recover from a committed `.env` file.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use serde::Serialize;

use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::ops::checklist::{Checklist, Item, STATE_PATH};
use crate::ops::git::Git;
use crate::ops::history::{self, CommittedFile};
use crate::output::Output;
use crate::share::prompt::interactive;
use crate::ui::{Page, Text, dim, plural, strong};

/// Commits listed for one file.
const LISTED_COMMITS: usize = 10;

/// Arguments for `envsift panic`.
#[derive(Debug, Clone, Args)]
pub struct PanicArgs {
    /// Committed file to look for (default: every `.env*` file in history).
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,

    /// Do not ask about each secret; print the checklist and save it.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

/// Everything `panic` found, for `--json`.
#[derive(Debug, Serialize)]
struct PanicReport<'a> {
    files: &'a [CommittedFile],
    commands: Vec<String>,
    checklist: &'a Checklist,
    /// The clone lacks older commits, which were not searched.
    shallow: bool,
}

const SHALLOW: &str = "This clone is shallow, so older commits were not searched.\n\
                       Run `git fetch --unshallow`, then `envsift panic` again.";

/// Runs `envsift panic`.
pub fn run(ctx: &Context, args: &PanicArgs) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let file = args
        .file
        .as_deref()
        .map(|path| repo_path(&ctx.root, git.dir(), path));
    let files = history::committed_env_files(&git, file.as_deref())?;
    let shallow = history::is_shallow(&git);
    let saved = Checklist::load(git.dir());
    let mut checklist = Checklist::build(&files, saved.as_ref());
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let commands = purge_commands(&paths);

    if ctx.output.is_json() {
        if !files.is_empty() {
            checklist.save(git.dir())?;
        }
        let report = PanicReport {
            files: &files,
            commands,
            checklist: &checklist,
            shallow,
        };
        ctx.output.json(&report)?;
        return Ok(status(&files));
    }
    if files.is_empty() {
        if shallow {
            ctx.output.warn(SHALLOW);
        } else {
            ctx.output
                .success("No env files with real values in the history of any branch.");
        }
        return Ok(ExitStatus::Success);
    }
    ctx.output.page(&file_page(&files));
    if shallow {
        ctx.output.warn(SHALLOW);
    }
    let bfg = history::bfg_command(&paths);
    print_purge(ctx.output, &commands, bfg.as_deref());
    checklist.save(git.dir())?;
    if !args.yes && interactive() && checklist.pending() > 0 {
        ask(ctx.output, &mut checklist, git.dir())?;
    }
    print_checklist(ctx.output, &checklist);
    Ok(status(&files))
}

fn status(files: &[CommittedFile]) -> ExitStatus {
    if files.is_empty() {
        ExitStatus::Success
    } else {
        ExitStatus::Findings
    }
}

/// `--file` as a path relative to the repository root with `/` separators.
fn repo_path(cwd: &Path, top: &Path, file: &Path) -> String {
    let absolute = if file.is_absolute() {
        file.to_path_buf()
    } else {
        cwd.join(file)
    };
    let relative = match canonical(&absolute).strip_prefix(canonical(top)) {
        Ok(relative) => relative.to_path_buf(),
        Err(_) => file.to_path_buf(),
    };
    let text = relative.to_string_lossy().replace('\\', "/");
    text.trim_start_matches("./").to_owned()
}

/// The canonical path, or the canonical parent joined with the name when the file is gone.
fn canonical(path: &Path) -> PathBuf {
    if let Ok(path) = std::fs::canonicalize(path) {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            canonical(parent).join(name)
        }
        _ => path.to_path_buf(),
    }
}

fn purge_commands(paths: &[String]) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }
    let Some(filter) = history::filter_repo_command(paths) else {
        return Vec::new();
    };
    let push = "git push --force --all && git push --force --tags";
    vec![filter, push.to_owned()]
}

/// One section per committed file: its commits and what they held.
fn file_page(files: &[CommittedFile]) -> Page {
    let mut page = Page::new();
    for file in files {
        let commits = plural(file.commits.len(), "commit");
        let state = if file.tracked {
            "still in the current commit"
        } else {
            "deleted since, but still in history"
        };
        page.section(&file.path, &format!("was committed ({commits}, {state})"));
        for commit in file.commits.iter().take(LISTED_COMMITS) {
            let sha: String = commit.sha.chars().take(10).collect();
            let date = commit.date.get(..10).unwrap_or(&commit.date);
            let what = format!("{}  {}  {}", commit.author, commit.change, commit.subject);
            page.line(dim(format!("{sha}  {date}  ")) + what);
        }
        if file.commits.len() > LISTED_COMMITS {
            let hidden = file.commits.len() - LISTED_COMMITS;
            page.line(dim(format!(
                "and {hidden} more (--json lists every commit)"
            )));
        }
        if file.leaks.is_empty() {
            page.line("No known secret formats in it, but treat every value as leaked.");
        } else {
            page.line("Secrets in the committed versions (masked):");
            for leak in &file.leaks {
                let masked = leak.masked.join(", ");
                let variable = strong(&leak.variable);
                page.line(Text::from("  ") + variable + format!("  {}  {masked}", leak.label));
            }
        }
    }
    page.end_section();
    page
}

fn print_purge(output: Output, commands: &[String], bfg: Option<&str>) {
    output.line("");
    output.line("Remove the files from every commit (install git-filter-repo first):");
    if commands.is_empty() {
        output.line("    There is no command to copy: a file has a name that is not safe in one.");
    }
    // Printed unwrapped, so that they can be copied.
    for command in commands {
        output.line(&format!("    {command}"));
    }
    if let Some(bfg) = bfg {
        output.line("Or with BFG (matches file names anywhere):");
        // The files that were found: a pattern like `.env*` would delete templates too.
        output.line(&format!(
            "    {bfg} && git reflog expire --expire=now --all"
        ));
        output.line("    git gc --prune=now --aggressive");
    }
    output.warn(
        "History rewrites change commit IDs: collaborators must re-clone or reset to it. \
         Forks, open pull requests and caches can keep old copies.",
    );
    output.warn("Purging only hides the values: rotate every secret below first.");
}

fn print_checklist(output: Output, checklist: &Checklist) {
    if checklist.items.is_empty() {
        return;
    }
    let mut page = Page::new();
    let pending = checklist.pending();
    let note = format!("{pending} left, saved in {STATE_PATH}");
    page.section("Rotation checklist", &note);
    for item in &checklist.items {
        page.line(checklist_line(item));
    }
    output.page(&page);
}

fn checklist_line(item: &Item) -> String {
    let mark = if item.rotated { "[x]" } else { "[ ]" };
    let provider = item
        .provider
        .as_deref()
        .map_or_else(String::new, |provider| format!(" ({provider})"));
    let url = item
        .revoke_url
        .as_deref()
        .map_or_else(String::new, |url| format!(" -> {url}"));
    format!("{mark} {} in {}{provider}{url}", item.variable, item.path)
}

/// Asks about each pending item and saves after every answer. `q` stops early.
fn ask(output: Output, checklist: &mut Checklist, root: &Path) -> Result<(), CliError> {
    output.line("Mark each secret once it is rotated (y = rotated, n = not yet, q = stop).");
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let pending: Vec<usize> = (0..checklist.items.len())
        .filter(|index| !checklist.items[*index].rotated)
        .collect();
    for index in pending {
        let line = checklist_line(&checklist.items[index]);
        let mut stderr = io::stderr();
        write!(stderr, "{line}\n  Rotated? [y/N/q] ")
            .and_then(|()| stderr.flush())
            .map_err(|error| CliError::io("writing the prompt", error))?;
        let Some(answer) = lines.next() else {
            break;
        };
        let answer = answer.map_err(|error| CliError::io("reading the answer", error))?;
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => {
                checklist.items[index].mark_rotated();
                checklist.save(root)?;
            }
            "q" | "quit" => break,
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_checklist_lines() {
        let mut item = Item {
            id: ".env:STRIPE_KEY".to_owned(),
            path: ".env".to_owned(),
            variable: "STRIPE_KEY".to_owned(),
            provider: Some("Stripe".to_owned()),
            revoke_url: Some("https://dashboard.stripe.com/apikeys".to_owned()),
            rotated: false,
            rotated_at: None,
        };
        let line = checklist_line(&item);
        let expected = "[ ] STRIPE_KEY in .env (Stripe) -> https://dashboard.stripe.com/apikeys";
        assert_eq!(line, expected);
        item.mark_rotated();
        assert!(checklist_line(&item).starts_with("[x]"));
    }

    #[test]
    fn resolves_file_paths_against_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        std::fs::create_dir_all(top.join("apps")).unwrap();
        let path = repo_path(&top.join("apps"), top, Path::new(".env"));
        assert_eq!(path, "apps/.env");
        let local = repo_path(top, top, Path::new("./.env.local"));
        assert_eq!(local, ".env.local");
    }
}
