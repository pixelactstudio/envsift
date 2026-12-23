//! `envsift panic`: recover from a committed `.env` file.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use envsift_core::quote::quote_name;
use serde::Serialize;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::error::{CliError, ExitStatus};
use crate::ops::checklist::{Checklist, Item, STATE_PATH};
use crate::ops::git::Git;
use crate::ops::history::{self, CommittedFile, Reach};
use crate::output::Output;
use crate::share::prompt::interactive;
use crate::ui::{Page, dim, plural, strong};

/// Commits listed for one file.
const LISTED_COMMITS: usize = 10;

/// Branches and tags named before the rest are only counted.
const LISTED_REFS: usize = 3;

/// Arguments for `envsift panic`.
#[derive(Debug, Clone, Args)]
pub struct PanicArgs {
    #[command(subcommand)]
    pub command: Option<PanicCommand>,

    /// Committed file to look for (default: every `.env*` file in history).
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,

    /// Do not ask about each secret; print the checklist and save it.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

/// `envsift panic` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum PanicCommand {
    /// Tick off secrets that are rotated.
    Done {
        /// A variable of the checklist, or `path:VARIABLE` for one file.
        #[arg(required = true, value_name = "VARIABLE")]
        variables: Vec<String>,
    },
}

impl PanicArgs {
    /// Full command name, for example `panic done`.
    pub fn name(&self) -> &'static str {
        match self.command {
            Some(PanicCommand::Done { .. }) => "panic done",
            None => "panic",
        }
    }
}

/// Everything `panic` found, for `--json`.
#[derive(Debug, Serialize)]
struct PanicReport<'a> {
    files: &'a [CommittedFile],
    /// Committed env files in which no secret was found.
    harmless: &'a [String],
    commands: Vec<String>,
    checklist: &'a Checklist,
    /// The clone lacks older commits, which were not searched.
    shallow: bool,
}

const SHALLOW: &str = "This clone is shallow, so older commits were not searched.\n\
                       Run `git fetch --unshallow`, then `envsift panic` again.";

const PARTIAL: &str = "This is a partial clone, so some old versions were not read.\n\
                       Run `git fetch --refetch --no-filter`, then `envsift panic` again.";

/// Runs `envsift panic`.
pub fn run(ctx: &Context, args: &PanicArgs) -> CommandResult {
    if let Some(PanicCommand::Done { variables }) = &args.command {
        return done(ctx, variables);
    }
    let git = Git::toplevel(&ctx.root)?;
    let file = args
        .file
        .as_deref()
        .map(|path| repo_path(&ctx.root, git.dir(), path));
    let found = history::committed_env_files(&git, file.as_deref())?;
    // A file that was asked for by name is shown whatever it holds.
    let (files, harmless): (Vec<CommittedFile>, Vec<CommittedFile>) = found
        .into_iter()
        .partition(|it| file.is_some() || !it.leaks.is_empty() || it.unread > 0);
    let harmless: Vec<String> = harmless.into_iter().map(|it| it.path).collect();
    let shallow = history::is_shallow(&git);
    let saved = Checklist::load(git.dir());
    let mut checklist = Checklist::build(&files, saved.as_ref());
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let (remotes, unsure) = remotes_with(&git, &files);
    let purge = Purge::new(git.dir(), &paths, remotes);

    if ctx.output.is_json() {
        if !files.is_empty() {
            save(ctx.output, &checklist, git.dir())?;
        }
        let report = PanicReport {
            files: &files,
            harmless: &harmless,
            commands: purge.map(|purge| purge.commands).unwrap_or_default(),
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
            // Said by name, so that a mistyped path does not read as a clean history.
            let clean = match &file {
                Some(file) => format!("{file} is in no commit of any branch or stash."),
                None => "No env files with real values in the history of any branch.".to_owned(),
            };
            ctx.output.success(&clean);
        }
        note_harmless(ctx.output, &harmless);
        return Ok(ExitStatus::Success);
    }
    ctx.output.page(&file_page(&files));
    note_harmless(ctx.output, &harmless);
    if shallow {
        ctx.output.warn(SHALLOW);
    }
    if files.iter().any(|file| file.unread > 0) {
        ctx.output.warn(PARTIAL);
    }
    let stashed = history::has_stash(&git);
    let worktrees = other_worktrees(&git, &files);
    print_purge(ctx.output, purge.as_ref(), stashed, &worktrees, &unsure);
    ctx.output.warn(if checklist.items.is_empty() {
        "Purging only hides the values. envsift found no secret in what it read: look at the \
         values yourself, and rotate what is one first."
    } else {
        "Purging only hides the values: rotate every secret below first."
    });
    save(ctx.output, &checklist, git.dir())?;
    if !args.yes && interactive() && checklist.pending() > 0 {
        if may_tick_off().is_ok() {
            ask(ctx.output, &mut checklist, git.dir())?;
        } else {
            ctx.output
                .note("Only the person who rotated a secret can tick it off.");
        }
    }
    print_checklist(ctx.output, &checklist);
    Ok(status(&files))
}

/// Only the person who rotated a secret can say so.
fn may_tick_off() -> Result<(), CliError> {
    refuse_agents("mark secrets as rotated")
}

/// Saves the checklist, and says so when that changed `.gitignore`.
fn save(output: Output, checklist: &Checklist, root: &Path) -> Result<(), CliError> {
    if checklist.save(root)? {
        output.note(&format!("Added {STATE_PATH} to .gitignore."));
    }
    Ok(())
}

/// Names the env files in git that hold no secret.
fn note_harmless(output: Output, harmless: &[String]) {
    if !harmless.is_empty() {
        let files = names(harmless);
        let note = format!("In git, and no secret found in any version: {files}.");
        output.note(&note);
    }
}

/// Marks secrets of the saved checklist as rotated.
fn done(ctx: &Context, variables: &[String]) -> CommandResult {
    may_tick_off()?;
    let git = Git::toplevel(&ctx.root)?;
    let Some(mut checklist) = Checklist::load(git.dir()) else {
        let error = CliError::Usage("there is no rotation checklist yet".to_owned());
        return Err(error.next_step("Run `envsift panic` to make it."));
    };
    let mut marked = Vec::new();
    for variable in variables {
        let before = marked.len();
        for item in &mut checklist.items {
            if item.variable == *variable || item.id == *variable {
                item.mark_rotated();
                marked.push(item.id.clone());
            }
        }
        if marked.len() == before {
            let error = CliError::Usage(format!("{variable} is not on the checklist"));
            return Err(error.next_step("`envsift panic --yes` prints the checklist."));
        }
    }
    checklist.save(git.dir())?;
    if ctx.output.is_json() {
        ctx.output.json(&checklist)?;
    } else {
        let secrets = plural(marked.len(), "secret");
        ctx.output.success(&format!("Marked {secrets} as rotated."));
        print_checklist(ctx.output, &checklist);
    }
    // A rotated secret has a new value, so the old one should be gone from the env files.
    for file in history::committed_env_files(&git, None)? {
        for leak in file.leaks {
            let id = format!("{}:{}", file.path, leak.variable);
            if let Some(held) = leak.in_use.filter(|_| marked.contains(&id)) {
                ctx.output.warn(&format!(
                    "{held} still holds the committed value of {}. Put the new one there.",
                    leak.variable
                ));
            }
        }
    }
    Ok(ExitStatus::Success)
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
    if path.exists() {
        return envsift_core::envfiles::canonical(path);
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            canonical(parent).join(name)
        }
        _ => path.to_path_buf(),
    }
}

/// How to take the files out of history. Throwaway clones are rewritten: in the repository itself
/// `git filter-repo` refuses, and forced it drops what is not committed, the env files with it.
struct Purge {
    /// Empty when a name is not safe in a command.
    commands: Vec<String>,
    /// What takes the place of the `filter-repo` lines with BFG.
    bfg: Vec<String>,
    /// The throwaway clones, as words of a command.
    scratches: Vec<String>,
    /// The remotes that have the files, each cleaned from a clone of its own: the branches of one
    /// must not overwrite those of another.
    remotes: Vec<String>,
}

impl Purge {
    /// `None` when there is nothing to remove, or a name is not safe in a command.
    fn new(top: &Path, paths: &[String], remotes: Vec<String>) -> Option<Self> {
        if paths.is_empty() {
            return None;
        }
        let word = |path: &Path| quote_name(&path.display().to_string());
        let folder = top.file_name()?.to_string_lossy();
        let filter = history::filter_repo_command(paths);
        let bfg = history::bfg_command(paths);
        let with_bfg = |scratch: &str| {
            let lines = bfg.as_ref().map(|bfg| {
                vec![
                    format!("{bfg} --no-blob-protection {scratch}"),
                    format!("git -C {scratch} reflog expire --expire=now --all"),
                    format!("git -C {scratch} gc --prune=now --aggressive"),
                ]
            });
            lines.unwrap_or_default()
        };
        let mut purge = Self {
            commands: Vec::new(),
            bfg: Vec::new(),
            scratches: Vec::new(),
            remotes,
        };
        for number in 1..=purge.remotes.len().max(1) {
            let suffix = match number {
                1 => String::new(),
                _ => format!("-{number}"),
            };
            let name = format!("{folder}-purge{suffix}.git");
            let scratch = word(&top.with_file_name(name))?;
            // Without a `filter-repo` line, BFG's lines take its place.
            let rewrite = match &filter {
                Some(filter) => vec![format!("git -C {scratch} {filter}")],
                None => with_bfg(&scratch),
            };
            if rewrite.is_empty() {
                break;
            }
            if filter.is_some() {
                purge.bfg.extend(with_bfg(&scratch));
            }
            if let Some(remote) = purge.remotes.get(number - 1) {
                let url = format!("\"$(git remote get-url {})\"", quote_name(remote)?);
                purge
                    .commands
                    .push(format!("git clone --mirror {url} {scratch}"));
                purge.commands.extend(rewrite);
                for refs in ["--all", "--tags"] {
                    let push = format!("git -C {scratch} push --force {refs} {url}");
                    purge.commands.push(push);
                }
            } else {
                let clone = format!("git clone --mirror {} {scratch}", word(top)?);
                purge.commands.push(clone);
                purge.commands.extend(rewrite);
                let refs = "\"+refs/heads/*:refs/heads/*\" \"+refs/tags/*:refs/tags/*\"";
                let take = format!("git fetch --update-head-ok {scratch} {refs}");
                purge.commands.push(take);
                let clean = [
                    "git reset",
                    "git reflog expire --expire=now --all",
                    "git gc --prune=now",
                ];
                purge.commands.extend(clean.map(str::to_owned));
            }
            purge.scratches.push(scratch);
        }
        Some(purge)
    }
}

/// The remotes to clean, `origin` first, and those that may only have a tag with the files.
fn remotes_with(git: &Git, files: &[CommittedFile]) -> (Vec<String>, Vec<String>) {
    let Ok(listed) = git.text(&["remote"]) else {
        return (Vec::new(), Vec::new());
    };
    let holds = |remote: &str| {
        let mut pushed = files.iter().flat_map(|file| &file.reach.pushed);
        pushed.any(|name| {
            let rest = name.strip_prefix(remote);
            rest.is_some_and(|branch| branch.starts_with('/'))
        })
    };
    let mut all: Vec<String> = listed.lines().map(str::to_owned).collect();
    all.sort_by_key(|remote| remote != "origin");
    let (with, without): (Vec<String>, Vec<String>) =
        all.into_iter().partition(|remote| holds(remote));
    if !with.is_empty() {
        return (with, Vec::new());
    }
    if files.iter().all(|file| file.reach.tags.is_empty()) {
        return (Vec::new(), Vec::new());
    }
    // A tag may have been pushed while no branch of a remote has the files, and which remote has
    // it is not known here. Only one is cleaned: a rewrite drops signatures, so it gives new ids
    // to commits that never had the files.
    let mut without = without.into_iter();
    (without.next().into_iter().collect(), without.collect())
}

/// The other worktrees that have a branch checked out whose history the steps rewrite.
fn other_worktrees(git: &Git, files: &[CommittedFile]) -> Vec<String> {
    let Ok(listed) = git.text(&["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let here = canonical(git.dir());
    let rewritten = |branch: &str| {
        let mut local = files.iter().flat_map(|file| &file.reach.local);
        local.any(|name| name == branch)
    };
    listed
        .split("\n\n")
        .filter_map(|block| {
            let mut lines = block.lines();
            let folder = lines.next()?.strip_prefix("worktree ")?;
            let branch = lines.find_map(|line| line.strip_prefix("branch refs/heads/"))?;
            let elsewhere = canonical(Path::new(folder)) != here && Path::new(folder).is_dir();
            (elsewhere && rewritten(branch)).then(|| folder.to_owned())
        })
        .collect()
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
            if file.unread == 0 {
                page.line("No secret found in it. Look at the values yourself to be sure.");
            }
        } else {
            page.line("Secrets in the committed versions (masked):");
            for leak in &file.leaks {
                let masked = leak.masked.join(", ");
                let variable = strong(&leak.variable);
                let used = match &leak.in_use {
                    Some(file) => format!(", still used in {file}"),
                    None => String::new(),
                };
                let what = format!("  {}  {masked}{used}", leak.label);
                page.item("  ", variable + what);
            }
        }
        if file.unread > 0 {
            let versions = plural(file.unread, "version");
            page.line(format!(
                "Not read: {versions} this partial clone lacks. Treat every value as leaked."
            ));
        }
        for line in whereabouts(&file.reach) {
            page.line(line);
        }
    }
    page.end_section();
    page.line(dim("Remote branches are as of your last fetch."));
    page
}

/// Where the committed versions still are, one fact per line.
fn whereabouts(reach: &Reach) -> Vec<String> {
    let mut lines = Vec::new();
    if !reach.pushed.is_empty() {
        let names = names(&reach.pushed);
        lines.push(format!("Pushed, so others can have it: {names}."));
    }
    if !reach.tags.is_empty() {
        let names = names(&reach.tags);
        lines.push(format!("In tags, which releases are made from: {names}."));
    }
    if reach.pushed.is_empty() && reach.tags.is_empty() {
        lines.push(if reach.local.is_empty() {
            "In no branch or tag: only stashes or old commits hold it.".to_owned()
        } else {
            let names = names(&reach.local);
            format!("Only here, in {names}: on no remote branch or tag.")
        });
    }
    if !reach.holding.is_empty() {
        let names = names(&reach.holding);
        lines.push(format!(
            "Still in the files, not only the history, of: {names}."
        ));
    }
    lines
}

/// The first few names, then how many more there are.
fn names(all: &[String]) -> String {
    let shown = all[..all.len().min(LISTED_REFS)].join(", ");
    match all.len().saturating_sub(LISTED_REFS) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn print_purge(
    output: Output,
    purge: Option<&Purge>,
    stashed: bool,
    worktrees: &[String],
    unsure: &[String],
) {
    output.line("");
    // Said before the commands: what they delete does not come back.
    if stashed {
        output.warn(
            "This repository has stashes. These steps can delete them: apply or drop them first.",
        );
    }
    let remotes = purge.map_or(&[][..], |purge| purge.remotes.as_slice());
    if !remotes.is_empty() {
        output.warn(
            "First push work that is only here. Then nobody may push until this is done: the \
             force-push overwrites what they push. A protected branch refuses it until its \
             protection is off.",
        );
    }
    if remotes.len() > 1 {
        let remotes = names(remotes);
        output.warn(&format!(
            "More than one remote may have the files ({remotes}): the steps clean each."
        ));
    }
    if !unsure.is_empty() {
        let unsure = names(unsure);
        output.warn(&format!(
            "{unsure} may have the tag; check with `git ls-remote --tags <name>`."
        ));
    }
    output.line("Remove the files from every commit (install git-filter-repo first):");
    let commands = purge.map_or(&[][..], |purge| purge.commands.as_slice());
    if commands.is_empty() {
        output.line("    There is no command to copy: a file has a name that is not safe in one.");
    }
    // Printed unwrapped, so that they can be copied.
    for command in commands {
        output.line(&format!("    {command}"));
    }
    if let Some(purge) = purge.filter(|_| !commands.is_empty()) {
        if !purge.bfg.is_empty() {
            // The files that were found: a pattern like `.env*` would delete templates too.
            output.line("Or with BFG (matches file names anywhere), in place of filter-repo:");
            for command in &purge.bfg {
                output.line(&format!("    {command}"));
            }
        }
        let scratches = purge.scratches.join(" and ");
        let next = if remotes.is_empty() {
            "Your files stay as they are"
        } else {
            "Then clone the repository again and copy your env files into it"
        };
        output.line(&format!(
            "{next}. Delete {scratches}, and add the files to .gitignore."
        ));
        if remotes.is_empty() && !worktrees.is_empty() {
            let folders = names(worktrees);
            output.line(&format!(
                "Run `git reset` in {folders} too: a commit there would add the files again."
            ));
        }
    }
    output.warn(
        "History rewrites change commit IDs: collaborators must re-clone or reset to it. \
         Forks keep their own copies, and GitHub keeps pull requests and cached pages until \
         GitHub Support removes them.",
    );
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
        // The box, then what wraps below itself.
        let line = checklist_line(item);
        let (checkbox, text) = line.split_at(4);
        page.item(checkbox, text);
    }
    if pending > 0 {
        let how = "Tick one off once it is rotated: envsift panic done <VARIABLE>";
        page.line(dim(how));
    }
    output.page(&page);
}

fn checklist_line(item: &Item) -> String {
    let mark = if item.rotated { "[x]" } else { "[ ]" };
    let provider = item
        .provider
        .as_deref()
        .map_or_else(String::new, |provider| format!(" ({provider})"));
    let action = item.revoke_url.as_deref().map_or_else(
        || " -> change it where it was made".to_owned(),
        |url| format!(" -> {url}"),
    );
    format!(
        "{mark} {} in {}{provider}{action}",
        item.variable, item.path
    )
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
    fn says_where_a_file_still_is() {
        let mut reach = Reach::default();
        let lines = whereabouts(&reach);
        assert_eq!(
            lines,
            ["In no branch or tag: only stashes or old commits hold it."]
        );
        reach.local = vec!["leak".to_owned()];
        let lines = whereabouts(&reach);
        assert!(lines[0].starts_with("Only here, in leak:"), "{lines:?}");
        reach.pushed = ["a", "b", "c", "d", "e"].map(str::to_owned).to_vec();
        let lines = whereabouts(&reach);
        assert_eq!(
            lines,
            ["Pushed, so others can have it: a, b, c and 2 more."]
        );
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
