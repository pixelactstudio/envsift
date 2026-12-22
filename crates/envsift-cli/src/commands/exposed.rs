//! `envsift exposed`: find secrets exposed on this machine.

mod redact;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::rules::Severity;
use envsift_core::time::{iso_from_unix, now_unix};
use serde::Serialize;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::{Paths, process_env};
use crate::error::{CliError, ExitStatus};
use crate::ops::ai::{Overrides, Tool};
use crate::ops::exposed::{
    self, AiSecrets, CODE_DIRS, Exposed, Exposure, Location, ScanOptions, Skipped, Source, places,
};
use crate::ops::ignored::IgnoreList;
use crate::ops::redact::FOLDER;
use crate::ops::{HOME_ENV, home_dir};
use crate::output::Output;
use crate::share::failed;
use crate::ui::{
    Callout, Page, Spinner, Text, Tone, accent, badge, dim, plural, score, strong, warn,
};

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

    /// Only report these kinds of places.
    #[arg(long, value_enum, value_name = "KIND", num_args = 1.., value_delimiter = ',')]
    #[arg(conflicts_with = "ai")]
    pub only: Vec<Source>,

    /// Only report what was seen or changed since a day: `2026-11-03`, or `7d` for 7 days ago.
    #[arg(long, value_name = "DAY", value_parser = day)]
    pub since: Option<String>,

    /// Leave secrets out from now on, by the id that the result gives each.
    #[arg(long, value_name = "ID", num_args = 1.., value_delimiter = ',')]
    pub ignore: Vec<String>,

    /// Report the ignored secrets too.
    #[arg(long, conflicts_with = "ignore")]
    pub no_ignore: bool,

    /// Take secrets out of the chats and file copies of your AI tools, by the id that the result
    /// gives each. Shows the files and asks first, and keeps a copy of each.
    #[arg(long, value_name = "ID", num_args = 1.., value_delimiter = ',')]
    #[arg(conflicts_with_all = ["ignore", "only", "since", "no_ignore"])]
    pub redact: Vec<String>,

    /// Put back what `--redact` took out, from the folder of its copies.
    #[arg(long, value_name = "DIR")]
    #[arg(conflicts_with_all = ["redact", "ai", "ignore", "only", "since", "no_ignore"])]
    pub restore: Option<PathBuf>,

    /// Home directory to scan (for tests; ENVSIFT_HOME works too).
    #[arg(long, value_name = "DIR", hide = true)]
    pub home: Option<PathBuf>,
}

/// Runs `envsift exposed`.
pub fn run(ctx: &Context, args: &ExposedArgs) -> CommandResult {
    if !args.redact.is_empty() {
        return redact::take_out(ctx, args);
    }
    if let Some(folder) = &args.restore {
        return redact::put_back(ctx, folder);
    }
    if !args.ignore.is_empty() {
        refuse_agents("leave secrets out of the results")?;
    }
    let history = !args.no_history;
    let mut options = scan_options(&ctx.root, &args.roots, args.home.clone(), history)?;
    options.ai_only = args.ai;
    options.only.clone_from(&args.only);
    options.since.clone_from(&args.since);
    // The first run starts the list: without it no secret has an id.
    let list = IgnoreList::open(&ctx.paths.config);
    if let Ok(list) = &list {
        list.apply(&mut options);
    }
    if args.no_ignore {
        options.ignored.clear();
    }
    let fingerprinter = new_fingerprinter()?;
    let (mut result, _) = collect(ctx.output, &options, &fingerprinter);
    let newly = if args.ignore.is_empty() {
        Vec::new()
    } else {
        ignore(&mut list?, &args.ignore, &mut result)?
    };
    let asked = asked_for(args);
    let asked = asked.as_deref();
    // The places are a map of the secrets on this machine, which no agent gets.
    if refuse_agents("show where secrets are").is_err() {
        let summary = Summary::of(&result);
        if ctx.output.is_json() {
            ctx.output.json(&summary)?;
        } else {
            ctx.output.page(&summary.page(asked));
        }
    } else if ctx.output.is_json() {
        ctx.output.json(&result)?;
    } else {
        let verbose = ctx.output.is_verbose();
        ctx.output.page(&page(&result, args.ai, verbose, asked));
        for secret in newly {
            let what = format!("{} ({})", secret.label, secret.masked);
            ctx.output.success(&format!("Left out from now on: {what}"));
        }
    }
    if result.exposures.is_empty() {
        Ok(ExitStatus::Success)
    } else {
        Ok(ExitStatus::Findings)
    }
}

/// `2026-11-03` as it is, or `7d` as the day that was 7 days ago.
fn day(text: &str) -> Result<String, String> {
    let days = text.strip_suffix('d');
    if let Some(days) = days.and_then(|days| days.parse::<u32>().ok()) {
        let then = now_unix().saturating_sub(i64::from(days) * 86_400);
        return Ok(iso_from_unix(then.max(0))[..10].to_owned());
    }
    let dated = text.len() == 10
        && text.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if dated {
        Ok(text.to_owned())
    } else {
        Err("give a day such as 2026-11-03, or 7d for the last 7 days".to_owned())
    }
}

/// What was asked for, when the search was narrowed.
fn asked_for(args: &ExposedArgs) -> Option<String> {
    let kinds = args.only.iter().copied().map(Source::as_str);
    let mut parts: Vec<String> = kinds.map(str::to_owned).collect();
    if let Some(day) = &args.since {
        parts.push(format!("since {day}"));
    }
    (!parts.is_empty()).then(|| format!("Only what you asked for: {}.", parts.join(", ")))
}

/// Puts the secrets with these ids on the list, and takes them out of the result.
fn ignore(
    list: &mut IgnoreList,
    ids: &[String],
    result: &mut Exposed,
) -> Result<Vec<Exposure>, CliError> {
    let mut chosen: Vec<Exposure> = Vec::new();
    for id in ids {
        let named = |item: &Exposure| item.id.as_deref() == Some(id.as_str());
        if chosen.iter().any(named) {
            continue;
        }
        let Some(at) = result.exposures.iter().position(named) else {
            let message = format!("no secret has the id {id}; `envsift exposed` shows the ids");
            return Err(CliError::Usage(message));
        };
        chosen.push(result.exposures.remove(at));
    }
    let entries = chosen.iter();
    list.add(entries.filter_map(|item| Some((item.id.as_deref()?, item.label.as_str()))))?;
    result.ignored += chosen.len();
    result.score = exposed::score(&result.exposures);
    Ok(chosen)
}

/// Scans, with a spinner that shows how much of the AI files is read.
fn collect(
    output: Output,
    options: &ScanOptions,
    fingerprinter: &Fingerprinter,
) -> (Exposed, AiSecrets) {
    let spinner = Spinner::start(output, "Looking for secrets");
    let mut shown = None;
    exposed::search(options, fingerprinter, &mut |done, total| {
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
    // Not a home that was named to be searched.
    let own = home.is_none();
    // Tool folders moved by the environment belong to the real home only.
    let own_home = own && process_env(HOME_ENV).is_none_or(|home| home.is_empty());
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
    let mut options = ScanOptions {
        roots: distinct_roots(candidates),
        home,
        history,
        ai_only: false,
        overrides,
        only: Vec::new(),
        since: None,
        ids: None,
        ignored: HashMap::new(),
        copies: None,
    };
    let paths = own.then(|| Paths::resolve(&process_env).ok()).flatten();
    if let Some(paths) = paths {
        // Copies that `--redact` kept are searched for too.
        options.copies = Some(paths.state.join(FOLDER));
        // What a person ignored stays out of every search of their home: the report's too.
        if let Some(list) = IgnoreList::read(&paths.config) {
            list.apply(&mut options);
        }
    }
    Ok(options)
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
    ignored: usize,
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
            ignored: result.ignored,
            skipped: result.skipped,
            note: AGENT_NOTE,
        }
    }

    fn page(&self, asked: Option<&str>) -> Page {
        let mut page = Page::new();
        if self.secrets == 0 && asked.is_some() {
            page.add(nothing_asked_for());
        } else if self.secrets == 0 {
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
        narrowed(&mut page, self.ignored, asked);
        page.line(dim(AGENT_NOTE));
        page
    }
}

/// A search that was narrowed found nothing of what was asked for, which is no clean bill.
fn nothing_asked_for() -> Callout {
    Callout::new(Tone::Dim, "Nothing found in what you asked for")
}

/// What was left out on purpose.
fn narrowed(page: &mut Page, ignored: usize, asked: Option<&str>) {
    if ignored > 0 {
        let secrets = plural(ignored, "ignored secret");
        page.line(dim(format!(
            "Left out: {secrets}. --no-ignore shows them too."
        )));
    }
    if let Some(asked) = asked {
        page.line(dim(asked));
    }
}

fn page(result: &Exposed, ai_only: bool, verbose: bool, asked: Option<&str>) -> Page {
    let mut page = Page::new();
    let seen = result
        .exposures
        .iter()
        .filter(|item| seen_by_ai(item))
        .count();
    if result.exposures.is_empty() && asked.is_some() {
        page.add(nothing_asked_for());
    } else if ai_only || seen > 0 {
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
        let shared = shared_advice(&result.exposures);
        for exposure in &result.exposures {
            let is_shared = shared.iter().any(|(action, _)| *action == exposure.action);
            add_exposure(&mut page, exposure, !is_shared);
        }
        page.end_section();
        for (action, labels) in &shared {
            page.item(accent("→ "), strong(first_of(labels)) + ": " + *action);
        }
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
    narrowed(&mut page, result.ignored, asked);
    if result.exposures.iter().any(|item| item.id.is_some()) {
        let how = "Not a secret, or dealt with? --ignore <id> leaves it out from now on.";
        page.line(dim(how));
    }
    let chat = |at: &Location| matches!(at.source, Source::AiChat | Source::AiCache);
    let in_chats = |item: &Exposure| item.id.is_some() && item.locations.iter().any(chat);
    if result.exposures.iter().any(in_chats) {
        let how = "Rotated it? --redact <id> takes it out of your AI chats.";
        page.line(dim(how));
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
    } else if holds_copies(result) {
        Callout::new(Tone::Warn, "No secrets found in your AI chats")
            .detail("Copies that envsift kept still hold what was taken out of them.")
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

/// Whether a folder of copies that `--redact` kept is still there.
fn holds_copies(result: &Exposed) -> bool {
    let copy = |at: &Location| at.source == Source::KeptCopy;
    let mut exposures = result.exposures.iter();
    exposures.any(|item| item.locations.iter().any(copy))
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

/// The advice that several secrets have in common, with their labels. It is said once, below them.
fn shared_advice(exposures: &[Exposure]) -> Vec<(&str, Vec<&str>)> {
    let mut advice: Vec<(&str, Vec<&str>)> = Vec::new();
    for exposure in exposures {
        let label = exposure.label.as_str();
        match advice.iter_mut().find(|(it, _)| *it == exposure.action) {
            Some((_, labels)) => labels.push(label),
            None => advice.push((exposure.action.as_str(), vec![label])),
        }
    }
    advice.retain(|(_, labels)| labels.len() > 1);
    advice
}

/// `A and B`, or `A, B and 9 more`. A label that is there twice gets its number: `A (2) and B`.
fn first_of(labels: &[&str]) -> String {
    let mut counted: Vec<(&str, usize)> = Vec::new();
    for label in labels {
        match counted.iter_mut().find(|(it, _)| it == label) {
            Some((_, count)) => *count += 1,
            None => counted.push((label, 1)),
        }
    }
    let shown = counted.iter().map(|(label, count)| match count {
        1 => (*label).to_owned(),
        _ => format!("{label} ({count})"),
    });
    let shown: Vec<String> = shown.collect();
    match shown.as_slice() {
        [first, second] => format!("{first} and {second}"),
        [first, second, ..] => {
            let others: usize = counted[2..].iter().map(|(_, count)| count).sum();
            format!("{first}, {second} and {others} more")
        }
        _ => shown.concat(),
    }
}

/// `has_advice` says whether what to do about it is listed here.
fn add_exposure(page: &mut Page, exposure: &Exposure, has_advice: bool) {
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
    if let Some(id) = &exposure.id {
        status += dim(format!("  id {id}"));
    }
    page.line(status);
    if let Some(day) = &exposure.ignored_on {
        let seen = exposure.last_chat().unwrap_or_default();
        page.line(warn(format!("ignored on {day}, seen again on {seen}")));
    }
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
    if has_advice {
        page.item(accent("→ "), exposure.action.as_str());
    }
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
    fn names_a_label_once() {
        assert_eq!(first_of(&["A", "B"]), "A and B");
        assert_eq!(first_of(&["A", "A"]), "A (2)");
        assert_eq!(first_of(&["A", "B", "A"]), "A (2) and B");
        let many = ["A", "B", "C", "D", "C"];
        assert_eq!(first_of(&many), "A, B and 3 more");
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
