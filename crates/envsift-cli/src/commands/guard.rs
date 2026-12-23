//! `envsift guard`: git hooks that block committed secrets.

use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::json;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::ops::allow;
use crate::ops::git::Git;
use crate::ops::hooks::{self, HOOK_NAMES, Install};
use crate::ops::staged::{self, Checked, Issue, Update};
use crate::output::Output;
use crate::ui::{Callout, Page, Spinner, Text, Tone, dim, location, mark, marked, plural};

/// Findings listed of each kind.
const LISTED: usize = 20;

/// Lefthook config file names, checked in the repository root.
const LEFTHOOK_FILES: &[&str] = &[
    "lefthook.yml",
    "lefthook.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
];

/// The config file of the pre-commit framework.
const PRE_COMMIT_FILE: &str = ".pre-commit-config.yaml";

/// Arguments for `envsift guard`.
#[derive(Debug, Clone, Args)]
pub struct GuardArgs {
    #[command(subcommand)]
    pub command: GuardCommand,
}

/// Git hooks that envsift handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Hook {
    /// Block staged `.env` files and live secrets.
    PreCommit,
    /// Block secrets in a commit message.
    CommitMsg,
    /// Block a push of commits that add secrets.
    PrePush,
    /// Report new variables after a pull.
    PostMerge,
    /// Report new variables after switching branches.
    PostCheckout,
}

/// `envsift guard` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum GuardCommand {
    /// Install the hooks, chaining existing ones.
    Install,
    /// Remove the hooks envsift installed.
    Uninstall,
    /// Check every file git tracks or would add for secrets.
    Scan {
        /// Folder or file to check (default: the whole repository).
        path: Option<PathBuf>,
    },
    /// Let a finding through from now on: it is written to .guard-allow.
    Allow {
        /// A file, or a file and a line: `src/app.ts:12`.
        #[arg(required = true, value_name = "PATH[:LINE]")]
        places: Vec<String>,
        /// Why it is fine, kept next to the entry.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
    },
    /// Run one hook (called by the installed hooks).
    Run {
        /// Hook to run.
        #[arg(value_enum)]
        hook: Hook,
        /// Arguments git passes to the hook.
        #[arg(hide = true, trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

impl GuardCommand {
    /// Full command name, for example `guard install`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Install => "guard install",
            Self::Uninstall => "guard uninstall",
            Self::Scan { .. } => "guard scan",
            Self::Allow { .. } => "guard allow",
            Self::Run { .. } => "guard run",
        }
    }
}

/// Where the hooks go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// A folder of hook scripts, with a name for messages.
    Directory(PathBuf, &'static str),
    /// Lefthook manages the hooks; print config instead of writing files.
    Lefthook(String),
    /// The pre-commit framework manages the hooks; print config instead of writing files.
    PreCommitFramework,
}

/// Runs `envsift guard`.
pub fn run(ctx: &Context, args: &GuardArgs) -> CommandResult {
    match &args.command {
        GuardCommand::Install => install(ctx),
        GuardCommand::Uninstall => uninstall(ctx),
        GuardCommand::Scan { path } => scan(ctx, path.as_deref()),
        GuardCommand::Allow { places, reason } => {
            allow_findings(ctx, places, reason.as_deref().unwrap_or_default())
        }
        GuardCommand::Run { hook, args } => match hook {
            Hook::PreCommit => pre_commit(ctx),
            Hook::CommitMsg => commit_msg(ctx, args),
            Hook::PrePush => pre_push(ctx, args),
            Hook::PostCheckout if is_file_checkout(args) => Ok(ExitStatus::Success),
            Hook::PostMerge | Hook::PostCheckout => post_update(ctx),
        },
    }
}

fn target(git: &Git) -> Result<Target, CliError> {
    let top = git.dir();
    if let Some(name) = LEFTHOOK_FILES.iter().find(|name| top.join(name).is_file()) {
        return Ok(Target::Lefthook((*name).to_owned()));
    }
    if top.join(".husky").is_dir() {
        return Ok(Target::Directory(top.join(".husky"), "husky"));
    }
    if let Some(path) = git.optional(&["config", "--get", "core.hooksPath"]) {
        let path = path.trim();
        if !path.is_empty() {
            return Ok(Target::Directory(top.join(path), "core.hooksPath"));
        }
    }
    if top.join(PRE_COMMIT_FILE).is_file() {
        return Ok(Target::PreCommitFramework);
    }
    Ok(Target::Directory(git_hooks(git)?, "git hooks"))
}

/// The folder git looks for hooks in when nothing else is set.
fn git_hooks(git: &Git) -> Result<PathBuf, CliError> {
    let hooks = git.text(&["rev-parse", "--git-path", "hooks"])?;
    Ok(git.dir().join(hooks.trim()))
}

/// What was done with one hook.
#[derive(Serialize)]
struct HookReport {
    hook: &'static str,
    status: &'static str,
    path: String,
}

/// Says what was done with a hook. With `--json`, [`finish`] does that at the end.
fn say(ctx: &Context, text: &str) {
    if !ctx.output.is_json() {
        ctx.output.success(text);
    }
}

/// Ends `install` and `uninstall`. `by_hand` is the config file that a person has to change.
fn finish(ctx: &Context, hooks: &[HookReport], by_hand: Option<&str>) -> CommandResult {
    if ctx.output.is_json() {
        ctx.output
            .json(&json!({ "hooks": hooks, "byHand": by_hand }))?;
    }
    Ok(ExitStatus::Success)
}

fn install(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let (directory, kind) = match target(&git)? {
        Target::Lefthook(file) => {
            if !ctx.output.is_json() {
                print_lefthook(ctx.output, &file);
            }
            return finish(ctx, &[], Some(&file));
        }
        Target::PreCommitFramework => {
            if !ctx.output.is_json() {
                print_pre_commit_framework(ctx.output);
            }
            return finish(ctx, &[], Some(PRE_COMMIT_FILE));
        }
        Target::Directory(directory, kind) => (directory, kind),
    };
    fs::create_dir_all(&directory)
        .map_err(|error| CliError::io("could not create the hooks folder", error))?;
    let mut done = Vec::new();
    for hook in HOOK_NAMES {
        let path = directory.join(hook);
        let shown = shown_path(git.dir(), &path);
        let existing = read_hook(&path)?;
        let (status, text) = match hooks::install(existing.as_deref(), hook) {
            Install::Create(text) => {
                say(ctx, &format!("{hook}: created {shown} ({kind})"));
                ("created", Some(text))
            }
            Install::Chain(text) => {
                say(ctx, &format!("{hook}: added to the existing {shown}"));
                ("added", Some(text))
            }
            Install::Update(text) => {
                say(ctx, &format!("{hook}: updated {shown}"));
                ("updated", Some(text))
            }
            Install::Unchanged => {
                say(ctx, &format!("{hook}: already installed in {shown}"));
                ("unchanged", None)
            }
            Install::NotShell => {
                let message = format!(
                    "{hook}: {shown} is not a shell script. Make it run `envsift guard run \
                     {hook}` with the same arguments and input."
                );
                ctx.output.warn(&message);
                ("not-shell", None)
            }
        };
        if let Some(text) = text {
            write_hook(&path, &text)?;
        }
        done.push(HookReport {
            hook,
            status,
            path: shown,
        });
    }
    finish(ctx, &done, None)
}

fn uninstall(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let mut by_hand = None;
    let directory = match target(&git)? {
        Target::Lefthook(file) => {
            let message = format!("Remove the envsift commands from {file} yourself.");
            ctx.output.warn(&message);
            return finish(ctx, &[], Some(&file));
        }
        Target::PreCommitFramework => {
            let message = format!("Remove the envsift hooks from {PRE_COMMIT_FILE} yourself.");
            ctx.output.warn(&message);
            by_hand = Some(PRE_COMMIT_FILE);
            // Installed before the repository moved to pre-commit.
            git_hooks(&git)?
        }
        Target::Directory(directory, _) => directory,
    };
    let mut done = Vec::new();
    for hook in HOOK_NAMES {
        let path = directory.join(hook);
        let shown = shown_path(git.dir(), &path);
        let Some(text) = read_hook(&path)? else {
            continue;
        };
        let Some(rest) = hooks::remove(&text) else {
            continue;
        };
        let status = if hooks::is_empty_hook(&rest) {
            fs::remove_file(&path)
                .map_err(|error| CliError::io(format!("could not remove {shown}"), error))?;
            say(ctx, &format!("{hook}: removed {shown}"));
            "removed"
        } else {
            write_hook(&path, &rest)?;
            say(
                ctx,
                &format!("{hook}: removed the envsift block from {shown}"),
            );
            "updated"
        };
        done.push(HookReport {
            hook,
            status,
            path: shown,
        });
    }
    finish(ctx, &done, by_hand)
}

fn read_hook(path: &Path) -> Result<Option<String>, CliError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CliError::io(
            format!("could not read {}", path.display()),
            error,
        )),
    }
}

fn write_hook(path: &Path, text: &str) -> Result<(), CliError> {
    let context = format!("could not write {}", path.display());
    fs::write(path, text).map_err(|error| CliError::io(context.clone(), error))?;
    make_executable(path).map_err(|error| CliError::io(context, error))
}

#[cfg(unix)]
fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o755);
    fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// A path relative to the repository root when it is inside it.
fn shown_path(top: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(top).unwrap_or(path);
    relative.display().to_string().replace('\\', "/")
}

fn print_lefthook(output: Output, file: &str) {
    output.warn(&format!(
        "This repository uses lefthook. Add this to {file}:"
    ));
    output.line("");
    for hook in HOOK_NAMES {
        // `{0}` is all that git passes to the hook, `{1}` the first of it.
        let run = match hook {
            "pre-commit" => format!("envsift guard run {hook}"),
            "commit-msg" | "pre-push" => format!("envsift guard run {hook} {{1}}"),
            _ => format!("envsift guard run {hook} {{0}}"),
        };
        let stdin = if hook == "pre-push" {
            "\n      use_stdin: true"
        } else {
            ""
        };
        output.line(&format!(
            "{hook}:\n  commands:\n    envsift:\n      run: {run}{stdin}"
        ));
    }
    output.line("");
    output.line("Then run `lefthook install`.");
}

fn print_pre_commit_framework(output: Output) {
    output.warn(&format!(
        "This repository uses pre-commit. Add this under `repos:` in {PRE_COMMIT_FILE}:"
    ));
    output.line("");
    output.line("  - repo: local\n    hooks:");
    for hook in HOOK_NAMES {
        let id = if hook == "pre-commit" {
            "envsift".to_owned()
        } else {
            format!("envsift-{hook}")
        };
        // pre-commit hands a `commit-msg` hook the file that holds the message.
        let files = if hook == "commit-msg" {
            ""
        } else {
            "\n        pass_filenames: false"
        };
        // Without `verbose`, pre-commit shows nothing of a hook that passes.
        output.line(&format!(
            "      - id: {id}\n        name: envsift guard ({hook})\n        \
             entry: envsift guard run {hook}\n        language: system\n        \
             stages: [{hook}]\n        always_run: true\n        verbose: true{files}"
        ));
    }
    output.line("");
    let types = HOOK_NAMES.map(|hook| format!("--hook-type {hook}"));
    let types = types.join(" ");
    output.line(&format!("Then run `pre-commit install {types}`."));
}

fn pre_commit(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let checked = staged::check_staged(&git).map_err(|error| {
        let step = "The commit was not checked. Look over `git diff --cached`, then use \
                    `git commit --no-verify`.";
        unchecked(error, step)
    })?;
    report(ctx, &git, &checked, "blocked this commit", commit_advice)
}

fn commit_msg(ctx: &Context, args: &[String]) -> CommandResult {
    let Some(file) = args.first() else {
        let message = "give the file that holds the message, as git does";
        return Err(CliError::Usage(message.to_owned()));
    };
    let git = Git::toplevel(&ctx.root)?;
    let checked = staged::check_message(&git, &ctx.root.join(file)).map_err(|error| {
        let step = "The message was not checked. `git commit --no-verify` commits all the same.";
        unchecked(error, step)
    })?;
    let stopped = "blocked this commit message";
    report(ctx, &git, &checked, stopped, message_advice)
}

fn pre_push(ctx: &Context, args: &[String]) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let checked = pushed(args)
        .and_then(|(updates, remote)| staged::check_pushed(&git, &updates, remote.as_deref()))
        .map_err(|error| {
            let step = "The push was not checked. `git push --no-verify` sends it all the same.";
            unchecked(error, step)
        })?;
    report(ctx, &git, &checked, "stopped this push", push_advice)
}

/// What a push sends and to which remote. Git says it on stdin, pre-commit in the environment.
fn pushed(args: &[String]) -> Result<(Vec<Update>, Option<String>), CliError> {
    if let Some(branch) = process_env("PRE_COMMIT_LOCAL_BRANCH") {
        // Both are unset when all of a branch is new to the remote.
        let update = Update {
            local: process_env("PRE_COMMIT_TO_REF").unwrap_or(branch),
            remote: process_env("PRE_COMMIT_FROM_REF"),
        };
        return Ok((vec![update], process_env("PRE_COMMIT_REMOTE_NAME")));
    }
    let remote = args.first().cloned();
    let mut stdin = io::stdin();
    // Run by hand: what the current branch would send.
    if stdin.is_terminal() {
        let head = Update {
            local: "HEAD".to_owned(),
            remote: None,
        };
        return Ok((vec![head], remote));
    }
    let mut input = String::new();
    stdin
        .read_to_string(&mut input)
        .map_err(|error| CliError::io("could not read what is pushed", error))?;
    Ok((updates(&input)?, remote))
}

/// The lines git hands `pre-push`: `<local ref> <local id> <remote ref> <remote id>`. A local
/// side that is no ref name is written as it was typed, such as `:/fix a bug`, with its spaces.
/// A line that cannot be read stops the push: what it sends would go unchecked.
fn updates(input: &str) -> Result<Vec<Update>, CliError> {
    let is_id = |id: &str| id.len() >= 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    // An id of zeros stands for none: the ref is deleted, or new on the remote.
    let id = |id: &str| (!id.bytes().all(|byte| byte == b'0')).then(|| id.to_owned());
    let mut updates = Vec::new();
    for line in input.lines().filter(|line| !line.is_empty()) {
        // From the right, where no field can hold a space.
        let fields: Vec<&str> = line.rsplitn(4, ' ').collect();
        let (local, remote) = match fields.as_slice() {
            &[remote, _, local, _] if is_id(local) && is_id(remote) => (local, remote),
            _ => {
                let message = "could not read what git says is pushed";
                return Err(CliError::failed("git", message));
            }
        };
        if let Some(local) = id(local) {
            updates.push(Update {
                local,
                remote: id(remote),
            });
        }
    }
    Ok(updates)
}

/// Git's third argument to `post-checkout` is 0 for a checkout of files, which pre-commit says
/// in the environment.
fn is_file_checkout(args: &[String]) -> bool {
    let flag = args.get(2).cloned();
    let flag = flag.or_else(|| process_env("PRE_COMMIT_CHECKOUT_TYPE"));
    flag.as_deref() == Some("0")
}

/// Prints what a hook that checks found. The exit status is what makes git stop.
fn report(
    ctx: &Context,
    git: &Git,
    checked: &Checked,
    stopped: &str,
    advice: fn(&Checked, bool) -> Callout,
) -> CommandResult {
    let found = !checked.blocked.is_empty() || !checked.warnings.is_empty();
    let unsaid = !checked.skipped.is_empty() || checked.commits_not_checked > 0;
    if ctx.output.is_json() {
        ctx.output.json(checked)?;
    } else if found {
        if ctx.output.is_quiet() && !checked.blocked.is_empty() {
            ctx.output.error(&format!("envsift guard {stopped}"));
        }
        // Hooks talk on stderr.
        let mut page = issues(checked, git.dir());
        let agent = refuse_agents("skip the check").is_err();
        page.add(advice(checked, agent));
        left_out(&mut page, checked);
        ctx.output.aside(&page);
    } else if unsaid || checked.allowed > 0 {
        let mut page = Page::new();
        left_out(&mut page, checked);
        ctx.output.aside(&page);
    }
    Ok(status(checked))
}

/// What cannot be checked is stopped, and the message says how to go on.
fn unchecked(error: CliError, person: &str) -> CliError {
    let step = if refuse_agents("skip the check").is_err() {
        "It was not checked, so it was stopped. Tell the person you work for."
    } else {
        person
    };
    error.next_step(step)
}

/// Writes the findings of the given places to `.guard-allow`.
fn allow_findings(ctx: &Context, places: &[String], reason: &str) -> CommandResult {
    refuse_agents("let findings of guard through")?;
    let mut added = Vec::new();
    let mut top = None;
    for place in places {
        let (path, line) = place_and_line(place);
        let start = ctx.root.join(path);
        let folder = start.parent().filter(|_| !start.is_dir());
        let git = Git::toplevel(folder.unwrap_or(&start))?;
        let Some(inside) = below(&git, &start) else {
            let message = format!("{place}: give a file inside the repository");
            return Err(CliError::Usage(message));
        };
        let checked = staged::check_tree(&git, Some(&inside), &|_, _| {})?;
        let found = checked.blocked.into_iter().chain(checked.warnings);
        let here: Vec<Issue> = found
            .filter(|issue| line.is_none_or(|line| issue.line == Some(line)))
            .collect();
        if here.is_empty() {
            let message = format!("{place}: guard finds nothing there to let through");
            return Err(CliError::Usage(message));
        }
        added.extend(here);
        top = Some(git.dir().to_path_buf());
    }
    if let Some(top) = &top {
        let entries = added.iter().map(|issue| {
            let fingerprint = issue.fingerprint.as_str();
            (issue.path.as_str(), issue.rule.as_str(), fingerprint)
        });
        allow::add(top, entries, reason)?;
    }
    if ctx.output.is_json() {
        ctx.output.json(&added)?;
    } else {
        for issue in &added {
            let line = issue
                .line
                .map_or_else(String::new, |line| format!(":{line}"));
            let message = format!("Allowed {}{line}: {}", issue.path, issue.label);
            ctx.output.success(&message);
        }
        let file = allow::FILE;
        ctx.output.line(&format!(
            "Commit {file}, so that everybody gets the same answer."
        ));
    }
    Ok(ExitStatus::Success)
}

/// `src/a.ts:12` as the path and the line.
fn place_and_line(place: &str) -> (&str, Option<usize>) {
    let split = place.rsplit_once(':');
    let numbered = split.and_then(|(path, line)| Some((path, line.parse().ok()?)));
    numbered.map_or((place, None), |(path, line)| (path, Some(line)))
}

/// What the result does not show: allowed findings and files that were not checked.
fn left_out(page: &mut Page, checked: &Checked) {
    if checked.allowed > 0 {
        let findings = plural(checked.allowed, "finding");
        let file = allow::FILE;
        page.line(dim(format!("{findings} let through by {file}.")));
    }
    if let Some(first) = checked.skipped.first() {
        let paths = plural(checked.skipped.len(), "path");
        let more = if checked.skipped.len() == 1 {
            ""
        } else {
            " and others"
        };
        let line = format!("Not checked, binary, too large or unreadable: {paths}, {first}{more}.");
        page.line(dim(line));
    }
    if checked.commits_not_checked > 0 {
        let older = plural(checked.commits_not_checked, "older commit");
        let newest = staged::MAX_PUSHED;
        let line = format!("Only the newest {newest} commits were checked, not {older}.");
        page.line(dim(line));
    }
}

fn scan(ctx: &Context, path: Option<&Path>) -> CommandResult {
    let start = path.map_or_else(|| ctx.root.clone(), |path| ctx.root.join(path));
    if !start.exists() {
        let message = format!("{} does not exist", start.display());
        return Err(CliError::Usage(message));
    }
    let folder = if start.is_file() {
        start.parent().unwrap_or(&ctx.root)
    } else {
        &start
    };
    let git = Git::toplevel(folder)?;
    let spinner = Spinner::start(ctx.output, "Checking files");
    let below = below(&git, &start);
    let checked = staged::check_tree(&git, below.as_deref(), &|done, total| {
        spinner.progress(done, total);
    })?;
    drop(spinner);
    if ctx.output.is_json() {
        ctx.output.json(&checked)?;
    } else {
        let mut page = issues(&checked, git.dir());
        page.add(scan_summary(&checked));
        left_out(&mut page, &checked);
        ctx.output.page(&page);
    }
    Ok(status(&checked))
}

/// `start` relative to the top folder of the repository; `None` for all of it.
fn below(git: &Git, start: &Path) -> Option<String> {
    let start = fs::canonicalize(start).ok()?;
    let top = fs::canonicalize(git.dir()).ok()?;
    let rest = start.strip_prefix(top).ok()?;
    let rest = rest.to_string_lossy().replace('\\', "/");
    (!rest.is_empty()).then_some(rest)
}

fn status(checked: &Checked) -> ExitStatus {
    if checked.blocked.is_empty() {
        ExitStatus::Success
    } else {
        ExitStatus::Findings
    }
}

/// The blocked and the doubtful places.
fn issues(checked: &Checked, top: &Path) -> Page {
    let mut page = Page::new();
    let lists = [
        ("Blocked", Tone::Bad, &checked.blocked),
        ("Worth a look", Tone::Warn, &checked.warnings),
    ];
    for (title, tone, issues) in lists {
        if issues.is_empty() {
            continue;
        }
        page.section(title, &plural(issues.len(), "finding"));
        for issue in issues.iter().take(LISTED) {
            page.item(mark(tone) + " ", describe(issue, top));
        }
        if issues.len() > LISTED {
            let hidden = issues.len() - LISTED;
            page.line(dim(format!("and {hidden} more (--json lists all)")));
        }
    }
    page.end_section();
    page
}

fn describe(issue: &Issue, top: &Path) -> Text {
    let place = match issue.line {
        // No link for an older commit or a message: it would not lead to that line.
        Some(line) if issue.commit.is_none() && top.join(&issue.path).is_file() => {
            location(top, &issue.path, line)
        }
        Some(line) => Text::from(format!("{}:{line}", issue.path)),
        None => Text::from(&issue.path),
    };
    let mut text = place + ": " + issue.label.as_str();
    if let Some(masked) = &issue.masked {
        text += format!(" ({masked})");
    }
    if let Some(used) = &issue.used_in {
        text += dim(format!("  copy of {used}"));
    }
    if let Some(commit) = &issue.commit {
        let short = commit.get(..7).unwrap_or(commit);
        text += dim(format!("  in commit {short}"));
    }
    text
}

/// What to do about a commit. An agent is told to ask, not how to get past the check.
fn commit_advice(checked: &Checked, agent: bool) -> Callout {
    if checked.blocked.is_empty() {
        let title = "envsift guard let this commit through";
        let how = if agent {
            "Tell the person you work for about the lines above."
        } else {
            "Check the lines above. `envsift:allow` on a line silences it."
        };
        return Callout::new(Tone::Warn, title).detail(marked(how));
    }
    // `git restore --staged` fails before the first commit.
    let fix = "Take env files out with `git rm --cached <file>`, which keeps the file, and add \
               them to .gitignore. Move secrets into env files, then rotate any that were shared.";
    let skip = if agent {
        "If a line holds no secret, ask the person you work for to look at it. Only they can \
         let it through."
    } else {
        "A false positive? `envsift guard allow <path>:<line>` remembers it, `envsift:allow` \
         on the line silences it, and `git commit --no-verify` skips the check once."
    };
    Callout::new(Tone::Bad, "envsift guard blocked this commit")
        .detail(marked(fix))
        .detail(marked(skip))
}

/// What to do about a commit message.
fn message_advice(checked: &Checked, agent: bool) -> Callout {
    if checked.blocked.is_empty() {
        return commit_advice(checked, agent);
    }
    let skip = if agent {
        "If it holds no secret, ask the person you work for to look at it. Only they can let \
         it through."
    } else {
        "A false positive? `envsift:allow` on the line silences it, and `git commit \
         --no-verify` skips the check once."
    };
    Callout::new(Tone::Bad, "envsift guard blocked this commit message")
        .detail(marked(
            "Take the secret out of the message and commit again.",
        ))
        .detail(marked(skip))
}

/// What to do about a push.
fn push_advice(checked: &Checked, agent: bool) -> Callout {
    if checked.blocked.is_empty() {
        let how = if agent {
            "Tell the person you work for about the lines above."
        } else {
            "Check the lines above."
        };
        return Callout::new(Tone::Warn, "envsift guard let this push through").detail(how);
    }
    let fix = "A new commit that deletes it is not enough: take it out of the commit that \
               added it (`git commit --amend` or `git rebase -i`), then push. Rotate it if it \
               has left this machine.";
    let skip = if agent {
        "If it holds no secret, ask the person you work for to look at it. Only they can let \
         it through."
    } else {
        "Rotated already, or no secret? `git push --no-verify` skips the check once."
    };
    Callout::new(Tone::Bad, "envsift guard stopped this push")
        .detail(marked(fix))
        .detail(marked(skip))
}

fn scan_summary(checked: &Checked) -> Callout {
    let files = plural(checked.files_checked, "file");
    let read = format!("{files} checked.");
    if !checked.blocked.is_empty() {
        let found = plural(checked.blocked.len(), "secret");
        return Callout::new(Tone::Bad, &format!("{found} to move out of git"))
            .detail(read)
            .next_step("envsift panic", "rotate the ones already committed");
    }
    if !checked.warnings.is_empty() {
        return Callout::new(Tone::Warn, "Nothing certain, but have a look").detail(read);
    }
    // Only a check of everything gets a check mark.
    if checked.skipped.is_empty() {
        Callout::new(Tone::Good, "No secrets found").detail(read)
    } else {
        Callout::new(Tone::Warn, "No secrets found in what could be read").detail(read)
    }
}

fn post_update(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let missing = staged::missing_locally(git.dir());
    if missing.names.is_empty() {
        return Ok(ExitStatus::Success);
    }
    let names = missing.names.join(", ");
    let sources = missing.sources.join(", ");
    let count = missing.names.len();
    ctx.output.warn(&format!(
        "envsift: {count} variable(s) from {sources} are not set locally: {names}"
    ));
    ctx.output
        .warn("Run `envsift setup` or `envsift team pull` to fill them in.");
    // Informational only: never fail a pull or a checkout.
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_findings() {
        let mut issue = Issue {
            path: ".env".to_owned(),
            line: None,
            label: "env file with real values".to_owned(),
            masked: None,
            used_in: None,
            commit: None,
            rule: "env-file".to_owned(),
            fingerprint: String::new(),
        };
        let line = |issue: &Issue| {
            let mut page = Page::new();
            page.item(mark(Tone::Bad) + " ", describe(issue, Path::new("/repo")));
            page.to_plain(80)
        };
        assert_eq!(line(&issue), "✗ .env: env file with real values\n");
        issue.path = "src/a.ts".to_owned();
        issue.line = Some(3);
        issue.label = "Stripe live secret key".to_owned();
        issue.masked = Some("sk_l••••9F2".to_owned());
        let expected = "✗ src/a.ts:3: Stripe live secret key (sk_l••••9F2)\n";
        assert_eq!(line(&issue), expected);
        issue.commit = Some("1a2b3c4d5e".to_owned());
        let expected = "✗ src/a.ts:3: Stripe live secret key (sk_l••••9F2)  in commit 1a2b3c4\n";
        assert_eq!(line(&issue), expected);
    }

    #[test]
    fn reads_the_refs_git_hands_pre_push() {
        let id = |digit: &str| digit.repeat(40);
        let (one, two, none) = (id("1"), id("2"), id("0"));
        let input = format!(
            "refs/heads/a {one} refs/heads/a {two}\n:/fix a bug {two} refs/heads/b {none}\n\
             (delete) {none} refs/heads/c {one}\n\n"
        );
        let update = |local: &str, remote: Option<&str>| Update {
            local: local.to_owned(),
            remote: remote.map(str::to_owned),
        };
        let expected = [update(&one, Some(&two)), update(&two, None)];
        assert_eq!(updates(&input).unwrap(), expected);
        let three = format!("{one} refs/heads/a {two}");
        for unread in ["refs/heads/a", "a b c d", &three] {
            assert!(updates(unread).is_err(), "{unread}");
        }
    }

    #[test]
    fn splits_the_line_off_a_place() {
        assert_eq!(place_and_line("src/a.ts:12"), ("src/a.ts", Some(12)));
        assert_eq!(place_and_line(".env"), (".env", None));
        assert_eq!(place_and_line("C:\\a"), ("C:\\a", None));
    }

    #[test]
    fn tells_an_agent_to_ask_not_how_to_skip() {
        let mut checked = Checked::default();
        checked.blocked.push(Issue {
            path: "a".to_owned(),
            line: Some(1),
            label: "x".to_owned(),
            masked: None,
            used_in: None,
            commit: None,
            rule: "x".to_owned(),
            fingerprint: String::new(),
        });
        for advice in [commit_advice, message_advice, push_advice] {
            let text = |agent| {
                let mut page = Page::new();
                page.add(advice(&checked, agent));
                page.to_plain(80)
            };
            let agent = text(true);
            assert!(!agent.contains("--no-verify"), "{agent}");
            assert!(!agent.contains("envsift:allow"), "{agent}");
            assert!(text(false).contains("--no-verify"));
        }
    }

    #[test]
    fn shows_paths_relative_to_the_repository() {
        let top = Path::new("/repo");
        let path = top.join(".git").join("hooks").join("pre-commit");
        assert_eq!(shown_path(top, &path), ".git/hooks/pre-commit");
    }
}
