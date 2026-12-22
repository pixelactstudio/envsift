//! `envsift exposed`: find secrets exposed on this machine.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::rules::Severity;
use serde::Serialize;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::ops::ai::{Overrides, Tool};
use crate::ops::exposed::{
    self, CODE_DIRS, Exposed, Exposure, Location, ScanOptions, Skipped, Source, places,
};
use crate::ops::{HOME_ENV, home_dir};
use crate::output::Output;
use crate::share::failed;
use crate::ui::{Callout, Page, Spinner, Text, Tone, accent, badge, dim, plural, score, strong};

/// Places shown for one secret.
const SHOWN_PLACES: usize = 6;

const AGENT_NOTE: &str = "envsift tells an AI agent how many secrets there are, not where. A \
                          person can see the places by running `envsift exposed` in their own \
                          terminal.";

/// Arguments for `envsift exposed`.
#[derive(Debug, Clone, Args)]
pub struct ExposedArgs {
    /// Only check what your AI coding tools have seen: chats, approvals and configs.
    #[arg(long)]
    pub ai: bool,

    /// Directories to search for `.env` files (default: common code directories).
    #[arg(long, value_name = "DIR", num_args = 1..)]
    pub roots: Vec<PathBuf>,

    /// Skip shell history files.
    #[arg(long)]
    pub no_history: bool,

    /// Home directory to scan (for tests; ENVSIFT_HOME works too).
    #[arg(long, value_name = "DIR", hide = true)]
    pub home: Option<PathBuf>,
}

/// Runs `envsift exposed`.
pub fn run(ctx: &Context, args: &ExposedArgs) -> CommandResult {
    let history = !args.no_history;
    let mut options = scan_options(&ctx.root, &args.roots, args.home.clone(), history)?;
    options.ai_only = args.ai;
    let fingerprinter = new_fingerprinter()?;
    let result = collect(ctx.output, &options, &fingerprinter);
    // The places are a map of the secrets on this machine, which no agent gets.
    if refuse_agents("show where secrets are").is_err() {
        let summary = Summary::of(&result);
        if ctx.output.is_json() {
            ctx.output.json(&summary)?;
        } else {
            ctx.output.page(&summary.page());
        }
    } else if ctx.output.is_json() {
        ctx.output.json(&result)?;
    } else {
        ctx.output
            .page(&page(&result, args.ai, ctx.output.is_verbose()));
    }
    if result.exposures.is_empty() {
        Ok(ExitStatus::Success)
    } else {
        Ok(ExitStatus::Findings)
    }
}

/// Scans, with a spinner that shows how much of the AI files is read.
fn collect(output: Output, options: &ScanOptions, fingerprinter: &Fingerprinter) -> Exposed {
    let spinner = Spinner::start(output, "Looking for secrets");
    let mut shown = None;
    exposed::scan_with(options, fingerprinter, &mut |done, total| {
        let percent = done.saturating_mul(100).checked_div(total);
        if let Some(percent) = percent.filter(|percent| shown != Some(*percent)) {
            shown = Some(percent);
            spinner.label(&format!("Reading AI chats ({percent}%)"));
        }
    })
}

/// What to scan: the home directory, and `roots` or the project plus the code folders that
/// exist in the home directory.
pub fn scan_options(
    project: &Path,
    roots: &[PathBuf],
    home: Option<PathBuf>,
    history: bool,
) -> Result<ScanOptions, CliError> {
    // Tool folders moved by the environment belong to the real home only.
    let own_home = home.is_none() && process_env(HOME_ENV).is_none_or(|home| home.is_empty());
    let moved = |name: &str| {
        let folder = process_env(name).filter(|folder| own_home && !folder.is_empty());
        folder.map(PathBuf::from)
    };
    let overrides = Overrides {
        claude: moved("CLAUDE_CONFIG_DIR"),
        codex: moved("CODEX_HOME"),
        copilot: moved("COPILOT_HOME"),
    };
    let Some(home) = home_dir(home) else {
        let message = format!("could not find the home directory; set {HOME_ENV}");
        return Err(CliError::Usage(message));
    };
    let home = fs::canonicalize(&home).unwrap_or(home);
    let mut candidates: Vec<PathBuf> = if roots.is_empty() {
        let code = CODE_DIRS.iter().map(|name| home.join(name));
        std::iter::once(project.to_path_buf()).chain(code).collect()
    } else {
        roots.to_vec()
    };
    candidates.retain(|root| root.is_dir());
    Ok(ScanOptions {
        roots: distinct_roots(candidates),
        home,
        history,
        ai_only: false,
        overrides,
    })
}

/// Canonical roots without duplicates or folders inside another root.
fn distinct_roots(candidates: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = candidates
        .into_iter()
        .map(|root| fs::canonicalize(&root).unwrap_or(root))
        .collect();
    roots.sort();
    roots.dedup();
    let mut kept: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !kept.iter().any(|parent| root.starts_with(parent)) {
            kept.push(root);
        }
    }
    kept
}

/// A fingerprinter with a fresh salt.
pub fn new_fingerprinter() -> Result<Fingerprinter, CliError> {
    Fingerprinter::new().map_err(|error| failed("fingerprint", error.to_string()))
}

/// What an agent is told: how many, never where.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    secrets: usize,
    seen_by_ai: usize,
    /// Places by kind, such as `shell-history`.
    places: BTreeMap<&'static str, usize>,
    severities: BTreeMap<&'static str, usize>,
    unreadable_ai_stores: usize,
    skipped: Skipped,
    note: &'static str,
}

impl Summary {
    fn of(result: &Exposed) -> Self {
        let mut kinds = BTreeMap::new();
        let mut severities = BTreeMap::new();
        for exposure in &result.exposures {
            *severities.entry(exposure.severity.as_str()).or_insert(0) += 1;
            for location in &exposure.locations {
                *kinds.entry(location.source.as_str()).or_insert(0) += 1;
            }
        }
        let seen = result.exposures.iter().filter(|item| seen_by_ai(item));
        Self {
            secrets: result.exposures.len(),
            seen_by_ai: seen.count(),
            places: kinds,
            severities,
            unreadable_ai_stores: result.ai.unreadable.len(),
            skipped: result.skipped,
            note: AGENT_NOTE,
        }
    }

    fn page(&self) -> Page {
        let mut page = Page::new();
        if self.secrets == 0 {
            let stores = self.unreadable_ai_stores;
            page.add(nothing_found(self.skipped, stores));
        } else {
            let secrets = plural(self.secrets, "secret");
            let title = format!("{secrets} exposed on this machine");
            let seen = format!("Seen by AI chats: {}.", self.seen_by_ai);
            page.add(Callout::new(Tone::Bad, &title).detail(seen));
        }
        for (kind, count) in &self.places {
            page.line(format!("{kind}: {}", places(*count)));
        }
        if let Some(line) = not_checked(self.skipped) {
            page.line(dim(line));
        }
        page.line(dim(AGENT_NOTE));
        page
    }
}

fn page(result: &Exposed, ai_only: bool, verbose: bool) -> Page {
    let mut page = Page::new();
    let seen = result
        .exposures
        .iter()
        .filter(|item| seen_by_ai(item))
        .count();
    if ai_only || seen > 0 {
        page.add(verdict(result, seen));
    } else if result.exposures.is_empty() {
        let files = plural(result.files, "file");
        let callout = nothing_found(result.skipped, result.ai.unreadable.len());
        page.add(callout.detail(format!("{files} checked.")));
    }
    if !result.exposures.is_empty() {
        let secrets = plural(result.exposures.len(), "secret");
        let found = places(result.places());
        let line = strong("Exposure score ") + score(result.score.value);
        page.add(line + format!("  {secrets} in {found}"));
        for exposure in &result.exposures {
            add_exposure(&mut page, exposure);
        }
        page.end_section();
    }
    if result.fakes > 0 {
        let fakes = plural(result.fakes, "fake key");
        page.line(dim(format!(
            "{fakes} made by envsift left out: not a leak."
        )));
    }
    if let Some(first) = result.ai.unreadable.first() {
        let stores = plural(result.ai.unreadable.len(), "AI store");
        let line = format!("Cannot be read, so not checked: {stores}, such as {first}.");
        page.line(dim(line));
    }
    if let Some(line) = not_checked(result.skipped) {
        add_skipped(&mut page, line, result, verbose);
    }
    page
}

/// What was left out: the counts, and with `--verbose` the paths.
fn add_skipped(page: &mut Page, line: String, result: &Exposed, verbose: bool) {
    let paths = &result.skipped_paths;
    if paths.is_empty() {
        page.line(dim(line));
        return;
    }
    if !verbose {
        page.line(dim(format!("{line} --verbose names them.")));
        return;
    }
    page.line(dim(line));
    for path in paths {
        page.line(dim(format!("  {path}")));
    }
    let left = result.skipped.too_large + result.skipped.unreadable;
    if left > paths.len() {
        page.line(dim(format!("  and {} more", left - paths.len())));
    }
}

/// Only a search that could look at everything gets a check mark.
fn nothing_found(skipped: Skipped, unreadable_stores: usize) -> Callout {
    if skipped == Skipped::default() && unreadable_stores == 0 {
        Callout::new(Tone::Good, "No exposed secrets found")
    } else {
        Callout::new(Tone::Warn, "No exposed secrets found in what could be read")
    }
}

/// What the search had to leave out, in one line.
pub fn not_checked(skipped: Skipped) -> Option<String> {
    let mut left = Vec::new();
    if skipped.too_large > 0 {
        let files = plural(skipped.too_large, "file");
        left.push(format!("{files} over the size limit"));
    }
    if skipped.unreadable > 0 {
        let paths = plural(skipped.unreadable, "path");
        left.push(format!("{paths} that cannot be read"));
    }
    if skipped.cut_short {
        left.push("what came after the file limit".to_owned());
    }
    (!left.is_empty()).then(|| format!("Not checked: {}.", left.join(", ")))
}

/// Whether the chat of an AI tool has it, so that its provider got it.
pub fn seen_by_ai(exposure: &Exposure) -> bool {
    !exposure.seen_by().is_empty()
}

/// The answer to "has your AI already seen your secrets?".
fn verdict(result: &Exposed, seen: usize) -> Callout {
    let ai = &result.ai;
    let files = plural(ai.files, "file");
    let bytes = size(ai.bytes);
    let tools = ai.tools.join(", ");
    let read = format!("Read {files} ({bytes}) of {tools}.");
    if seen > 0 {
        let title = format!("Your AI tools have seen {}", plural(seen, "secret"));
        let live = result.exposures.iter();
        let live = live.filter(|item| seen_by_ai(item) && !item.in_use.is_empty());
        let live = live.count();
        let callout = Callout::new(Tone::Bad, &title).detail(read);
        if live == 0 {
            return callout;
        }
        let live = plural(live, "secret");
        callout.detail(format!(
            "Still in your env files: {live}. Rotate those first."
        ))
    } else if kept(result) > 0 {
        let secrets = plural(kept(result), "secret");
        let detail = format!("{secrets} in configs, logs and file copies the tools keep.");
        Callout::new(Tone::Warn, "No secrets found in your AI chats")
            .detail(read)
            .detail(detail)
    } else if !ai.unreadable.is_empty() {
        Callout::new(Tone::Warn, "No secrets found in what could be read")
            .detail("Some AI stores cannot be read, so they are not checked.")
    } else if result.skipped != Skipped::default() {
        Callout::new(Tone::Warn, "No secrets found in what could be read")
            .detail("Some files could not be checked.")
    } else if ai.files == 0 {
        let looked = "Looked for Claude Code, Codex, Cursor, Gemini CLI, Copilot and others.";
        Callout::new(Tone::Dim, "No AI tool files found").detail(looked)
    } else {
        Callout::new(Tone::Good, "No secrets found in your AI tools")
            .detail(read)
            .detail("Tools change their formats, so this is not proof.")
    }
}

/// Secrets that AI tools keep outside their chats.
fn kept(result: &Exposed) -> usize {
    let outside = |at: &Location| matches!(at.source, Source::AiConfig | Source::AiCache);
    let exposures = result.exposures.iter();
    exposures
        .filter(|item| item.locations.iter().any(outside))
        .count()
}

/// `3 KB`, `12 MB`, `1.4 GB`.
fn size(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    if bytes < MB {
        format!("{} KB", bytes.div_ceil(1024))
    } else if bytes < GB {
        format!("{} MB", bytes / MB)
    } else {
        let tenths = bytes / (GB / 10);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

fn add_exposure(page: &mut Page, exposure: &Exposure) {
    let label = &exposure.label;
    let title = match exposure.provider.as_deref() {
        Some(provider) if !label.starts_with(provider) => format!("{label} ({provider})"),
        _ => label.clone(),
    };
    let count = places(exposure.locations.len());
    page.section(&title, &format!("{}  found in {count}", exposure.masked));
    let tone = match exposure.severity {
        Severity::Critical | Severity::High => Tone::Bad,
        Severity::Medium => Tone::Warn,
        _ => Tone::Dim,
    };
    let mut status = badge(tone, exposure.severity.as_str());
    let tools: Vec<&str> = exposure.seen_by().into_iter().map(Tool::name).collect();
    if !tools.is_empty() {
        status += format!(" seen by {}", tools.join(", "));
    }
    page.line(status);
    let elsewhere = exposure
        .locations
        .iter()
        .any(|at| at.source != Source::EnvFile);
    if let Some(first) = exposure.in_use.first().filter(|_| elsewhere) {
        let mut used = strong("still in use: ") + first.as_str();
        if exposure.in_use.len() > 1 {
            used += dim(format!(" and {} more", exposure.in_use.len() - 1));
        }
        page.line(used);
    }
    let lines = place_lines(&exposure.locations);
    let hidden = lines.len().saturating_sub(SHOWN_PLACES);
    for line in lines.into_iter().take(SHOWN_PLACES) {
        page.line(line);
    }
    if hidden > 0 {
        page.line(dim(format!("and {hidden} more (--json lists every place)")));
    }
    page.line(accent("→ ") + exposure.action.as_str());
    if let Some(url) = &exposure.revoke_url {
        if !exposure.action.contains(url.as_str()) {
            page.line(dim("  rotate: ") + url.as_str());
        }
    }
}

/// One line per place. The chats of one project that got the secret the same way share a line,
/// newest first, before the files.
pub fn place_lines(locations: &[Location]) -> Vec<Text> {
    let mut chats: Vec<(String, Option<&str>, usize)> = Vec::new();
    let mut files = Vec::new();
    for at in locations {
        let how = at.seen.as_ref().map(|seen| {
            let project = seen.project.as_deref();
            let project = project.and_then(|path| path.rsplit(['/', '\\']).next());
            let project = project.map_or_else(String::new, |name| format!(" in {name}"));
            let file = seen.file.as_deref();
            let file = file.map(|file| inside(file, seen.project.as_deref()));
            let how = seen.how.phrase(file);
            (
                seen.date.as_deref(),
                format!("{}{project}: {how}", seen.tool.name()),
            )
        });
        match how {
            Some((date, what)) if at.source == Source::AiChat => {
                match chats.iter_mut().find(|chat| chat.0 == what) {
                    Some(chat) => {
                        chat.1 = chat.1.max(date);
                        chat.2 += 1;
                    }
                    None => chats.push((what, date, 1)),
                }
            }
            how => {
                let mut line = Text::from(at.label());
                if let Some((_, what)) = how {
                    line += dim(format!("  {what}"));
                }
                files.push(line);
            }
        }
    }
    chats.sort_by_key(|chat| Reverse(chat.1));
    let chats = chats.into_iter().map(|(what, date, count)| {
        let mut line = Text::from(what);
        if let Some(date) = date {
            line += dim(format!("  {date}"));
        }
        if count > 1 {
            line += dim(format!("  ×{count}"));
        }
        line
    });
    chats.chain(files).collect()
}

/// `src/.env` for a file of the chat's project, else the whole path.
fn inside<'a>(file: &'a str, project: Option<&str>) -> &'a str {
    let rest = project.and_then(|project| file.strip_prefix(project));
    let rest = rest.and_then(|rest| rest.strip_prefix(['/', '\\']));
    rest.unwrap_or(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_nested_and_missing_roots() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let code = base.join("code");
        let app = code.join("app");
        fs::create_dir_all(&app).unwrap();
        let roots = distinct_roots(vec![app.clone(), code.clone(), code.clone()]);
        assert_eq!(roots, vec![code.clone()]);
        let options = scan_options(&app, &[], Some(base.clone()), true).unwrap();
        assert_eq!(options.roots, vec![code]);
        assert_eq!(options.home, base);
    }

    #[test]
    fn shortens_files_of_the_project() {
        assert_eq!(inside("/w/shop/.env", Some("/w/shop")), ".env");
        assert_eq!(
            inside("/w/shopping/.env", Some("/w/shop")),
            "/w/shopping/.env"
        );
        assert_eq!(inside("/etc/x", None), "/etc/x");
    }

    #[test]
    fn writes_sizes() {
        assert_eq!(size(10), "1 KB");
        assert_eq!(size(5 << 20), "5 MB");
        assert_eq!(size(3 << 29), "1.5 GB");
    }
}
