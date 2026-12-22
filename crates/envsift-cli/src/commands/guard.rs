//! `envsift guard`: git hooks that block committed secrets.

use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};

use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::ops::git::Git;
use crate::ops::hooks::{self, HOOK_NAMES, Install};
use crate::ops::staged::{self, Checked, Issue};
use crate::output::Output;
use crate::ui::{
    Callout, Page, Spinner, Text, Tone, dim, location, mark, marked, plural,
};

/// Findings listed of each kind.
const LISTED: usize = 20;

/// Lefthook config file names, checked in the repository root.
const LEFTHOOK_FILES: &[&str] = &[
    "lefthook.yml",
    "lefthook.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
];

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
}

/// Runs `envsift guard`.
pub fn run(ctx: &Context, args: &GuardArgs) -> CommandResult {
    match &args.command {
        GuardCommand::Install => install(ctx),
        GuardCommand::Uninstall => uninstall(ctx),
        GuardCommand::Scan { path } => scan(ctx, path.as_deref()),
        GuardCommand::Run { hook, args } => match hook {
            Hook::PreCommit => pre_commit(ctx),
            // The third argument is 1 for a branch checkout and 0 for a file checkout.
            Hook::PostCheckout if args.get(2).is_some_and(|flag| flag == "0") => {
                Ok(ExitStatus::Success)
            }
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
    let hooks = git.text(&["rev-parse", "--git-path", "hooks"])?;
    Ok(Target::Directory(top.join(hooks.trim()), "git hooks"))
}

fn install(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let (directory, kind) = match target(&git)? {
        Target::Lefthook(file) => {
            print_lefthook(ctx.output, &file);
            return Ok(ExitStatus::Success);
        }
        Target::Directory(directory, kind) => (directory, kind),
    };
    fs::create_dir_all(&directory)
        .map_err(|error| CliError::io("could not create the hooks folder", error))?;
    for hook in HOOK_NAMES {
        let path = directory.join(hook);
        let shown = shown_path(git.dir(), &path);
        let existing = read_hook(&path)?;
        let text = match hooks::install(existing.as_deref(), hook) {
            Install::Create(text) => {
                ctx.output
                    .success(&format!("{hook}: created {shown} ({kind})"));
                text
            }
            Install::Chain(text) => {
                ctx.output
                    .success(&format!("{hook}: added to the existing {shown}"));
                text
            }
            Install::Update(text) => {
                ctx.output.success(&format!("{hook}: updated {shown}"));
                text
            }
            Install::Unchanged => {
                ctx.output
                    .success(&format!("{hook}: already installed in {shown}"));
                continue;
            }
            Install::NotShell => {
                let message = format!(
                    "{hook}: {shown} is not a shell script. Add this command to it yourself: \
                     envsift guard run {hook}"
                );
                ctx.output.warn(&message);
                continue;
            }
        };
        write_hook(&path, &text)?;
    }
    Ok(ExitStatus::Success)
}

fn uninstall(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let directory = match target(&git)? {
        Target::Lefthook(file) => {
            let message = format!("Remove the envsift commands from {file} yourself.");
            ctx.output.warn(&message);
            return Ok(ExitStatus::Success);
        }
        Target::Directory(directory, _) => directory,
    };
    for hook in HOOK_NAMES {
        let path = directory.join(hook);
        let shown = shown_path(git.dir(), &path);
        let Some(text) = read_hook(&path)? else {
            continue;
        };
        let Some(rest) = hooks::remove(&text) else {
            continue;
        };
        if hooks::is_empty_hook(&rest) {
            fs::remove_file(&path)
                .map_err(|error| CliError::io(format!("could not remove {shown}"), error))?;
            ctx.output.success(&format!("{hook}: removed {shown}"));
        } else {
            write_hook(&path, &rest)?;
            ctx.output
                .success(&format!("{hook}: removed the envsift block from {shown}"));
        }
    }
    Ok(ExitStatus::Success)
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
        let run = if hook == "pre-commit" {
            format!("envsift guard run {hook}")
        } else {
            format!("envsift guard run {hook} {{0}}")
        };
        output.line(&format!(
            "{hook}:\n  commands:\n    envsift:\n      run: {run}"
        ));
    }
    output.line("");
    output.line("Then run `lefthook install`.");
}

fn pre_commit(ctx: &Context) -> CommandResult {
    let git = Git::toplevel(&ctx.root)?;
    let checked = staged::check_staged(&git)?;
    if ctx.output.is_json() {
        ctx.output.json(&checked)?;
    } else if !checked.blocked.is_empty() || !checked.warnings.is_empty() {
        if ctx.output.is_quiet() && !checked.blocked.is_empty() {
            ctx.output.error("envsift guard blocked this commit");
        }
        // Hooks talk on stderr.
        let mut page = issues(&checked, git.dir());
        page.add(commit_advice(&checked));
        ctx.output.aside(&page);
    }
    Ok(status(&checked))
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
    let checked = staged::check_tree(&git, below(&git, &start).as_deref())?;
    drop(spinner);
    if ctx.output.is_json() {
        ctx.output.json(&checked)?;
    } else {
        let mut page = issues(&checked, git.dir());
        page.add(scan_summary(&checked));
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
            page.line(describe(issue, tone, top));
        }
        if issues.len() > LISTED {
            let hidden = issues.len() - LISTED;
            page.line(dim(format!("and {hidden} more (--json lists all)")));
        }
    }
    page.end_section();
    page
}

fn describe(issue: &Issue, tone: Tone, top: &Path) -> Text {
    let place = match issue.line {
        Some(line) => location(top, &issue.path, line),
        None => Text::from(&issue.path),
    };
    let mut text = mark(tone) + " " + place + ": " + issue.label.as_str();
    if let Some(masked) = &issue.masked {
        text += format!(" ({masked})");
    }
    if let Some(used) = &issue.used_in {
        text += dim(format!("  copy of {used}"));
    }
    text
}

fn commit_advice(checked: &Checked) -> Callout {
    if checked.blocked.is_empty() {
        let title = "envsift guard let this commit through";
        let how = "Check the lines above. `envsift:allow` on a line silences it.";
        return Callout::new(Tone::Warn, title).detail(marked(how));
    }
    let fix = "Unstage env files with `git restore --staged <file>` and add them to \
               .gitignore. Move secrets into env files, then rotate any that were shared.";
    let skip = "A false positive? Add `envsift:allow` to the line, or skip the check once: \
                `git commit --no-verify`.";
    Callout::new(Tone::Bad, "envsift guard blocked this commit")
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
    if checked.warnings.is_empty() {
        Callout::new(Tone::Good, "No secrets found").detail(read)
    } else {
        Callout::new(Tone::Warn, "Nothing certain, but have a look").detail(read)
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
        };
        let line = |issue: &Issue| {
            let mut page = Page::new();
            page.line(describe(issue, Tone::Bad, Path::new("/repo")));
            page.to_plain(80)
        };
        assert_eq!(line(&issue), "✗ .env: env file with real values\n");
        issue.path = "src/a.ts".to_owned();
        issue.line = Some(3);
        issue.label = "Stripe live secret key".to_owned();
        issue.masked = Some("sk_l••••9F2".to_owned());
        let expected = "✗ src/a.ts:3: Stripe live secret key (sk_l••••9F2)\n";
        assert_eq!(line(&issue), expected);
    }

    #[test]
    fn shows_paths_relative_to_the_repository() {
        let top = Path::new("/repo");
        let path = top.join(".git").join("hooks").join("pre-commit");
        assert_eq!(shown_path(top, &path), ".git/hooks/pre-commit");
    }
}
