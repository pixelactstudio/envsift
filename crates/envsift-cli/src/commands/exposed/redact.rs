//! `envsift exposed --redact` and `--restore`: takes secrets out of the files of the AI tools, and
//! puts them back. Both change files of other programs, so a person is asked first.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use envsift_core::quote::quote_name;

use super::{ExposedArgs, collect, new_fingerprinter, scan_options};
use crate::broker::caller::refuse_agents;
use crate::commands::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::ops::exposed::{Exposure, display_path, places};
use crate::ops::ignored::IgnoreList;
use crate::ops::redact::{self, Backup, Done, Finder, Plan};
use crate::ui::{Callout, Page, Text, Tone, dim, plural, prompt, strong};

/// Folder of the copies, in the state folder.
const BACKUPS: &str = "redacted";

/// Takes the secrets with the ids of `--redact` out of the files of the AI tools.
pub fn take_out(ctx: &Context, args: &ExposedArgs) -> CommandResult {
    refuse_agents("take secrets out of AI chats")?;
    can_ask(ctx, "--redact")?;
    let mut options = scan_options(&ctx.root, &args.roots, args.home.clone(), false)?;
    options.ai_only = true;
    IgnoreList::open(&ctx.paths.config)?.apply(&mut options);
    // An ignored secret can be taken out all the same.
    options.ignored.clear();
    let fingerprinter = new_fingerprinter()?;
    let (result, ai) = collect(ctx.output, &options, &fingerprinter);

    let mut values = Vec::new();
    let mut held = HashSet::new();
    for id in &args.redact {
        let Some(secret) = ai.held.get(id) else {
            let message = format!(
                "no secret in an AI chat has the id {id}; `envsift exposed` shows the ids. A \
                 password that no env file holds any more is not found."
            );
            return Err(CliError::Usage(message));
        };
        values.push(secret.value.as_str());
        held.extend(secret.files.iter().cloned());
    }
    let finder = Finder::new(values.iter().copied())?;
    let plan = redact::plan(&ai.files, &held, &finder);

    let home = options.home.as_path();
    let chosen = result.exposures.iter().filter(|item| {
        let id = item.id.as_ref();
        id.is_some_and(|id| args.redact.contains(id))
    });
    ctx.output.page(&plan_page(chosen, &plan, home));
    if plan.changes.is_empty() {
        return Ok(status(plan.kept.is_empty()));
    }
    let files = plural(plan.changes.len(), "file");
    if !prompt::confirm(&format!("Take the secrets out of {files}?"), false)? {
        ctx.output.line("Nothing was changed.");
        return Ok(ExitStatus::Findings);
    }
    let done = redact::apply(&plan.changes, &ctx.paths.state.join(BACKUPS))?;
    let still = redact::still_holding(&done, &ai.files, &ai.searcher, &values);
    ctx.output.page(&done_page(&done, &still, home));
    let clean = done.skipped.is_empty() && still.is_empty() && plan.kept.is_empty();
    Ok(status(clean))
}

/// Puts back what `--redact` took out, from the copies in `folder`.
pub fn put_back(ctx: &Context, folder: &Path) -> CommandResult {
    refuse_agents("put secrets back into AI chats")?;
    can_ask(ctx, "--restore")?;
    let backup = Backup::open(folder)?;
    let mut page = Page::new();
    page.section("To put back", &plural(backup.files().len(), "file"));
    for path in backup.files() {
        page.line(path.display().to_string());
    }
    page.end_section();
    let title = "This writes the secrets into these files again";
    page.add(Callout::new(Tone::Warn, title));
    ctx.output.page(&page);
    if !prompt::confirm("Put them back?", false)? {
        ctx.output.line("Nothing was changed.");
        return Ok(ExitStatus::Success);
    }
    let restored = backup.restore()?;
    let mut page = Page::new();
    let files = plural(restored.files.len(), "file");
    page.add(match restored.files.len() {
        0 => Callout::new(Tone::Warn, "Nothing was put back"),
        _ => Callout::new(Tone::Good, &format!("Put back in {files}")),
    });
    left_alone(&mut page, &restored.skipped, None);
    ctx.output.page(&page);
    Ok(status(restored.skipped.is_empty()))
}

/// Fails before any work when there is nobody to ask: there is no flag that says yes.
fn can_ask(ctx: &Context, flag: &str) -> Result<(), CliError> {
    let message = format!("{flag} asks before it changes files");
    if ctx.output.is_json() {
        return Err(CliError::Usage(message).why("`--json` has nobody to ask"));
    }
    if prompt::interactive() {
        return Ok(());
    }
    Err(CliError::Usage(message)
        .why("there is no terminal to ask in")
        .next_step("run it in a terminal"))
}

fn status(clean: bool) -> ExitStatus {
    if clean {
        ExitStatus::Success
    } else {
        ExitStatus::Findings
    }
}

/// What would change, shown before the question.
fn plan_page<'a>(chosen: impl Iterator<Item = &'a Exposure>, plan: &Plan, home: &Path) -> Page {
    let mut page = Page::new();
    page.section("To take out", "");
    for exposure in chosen {
        page.line(strong(&exposure.label) + dim(format!("  {}", exposure.masked)));
        if let Some(url) = &exposure.revoke_url {
            page.line(dim(format!("Rotate it at {url}")));
        }
    }
    if !plan.changes.is_empty() {
        page.section("Files to change", &plural(plan.changes.len(), "file"));
        for change in &plan.changes {
            let path = Text::from(display_path(&change.path, home));
            page.line(path + dim(format!("  {}", places(change.places.len()))));
        }
    }
    if !plan.kept.is_empty() {
        page.section("Stays as it is", "");
        for (path, why) in &plan.kept {
            page.line(display_path(path, home));
            page.line(dim(format!("  {why}")));
        }
    }
    page.end_section();
    let had = "the AI's provider already has it.";
    if plan.changes.is_empty() {
        let callout = Callout::new(Tone::Warn, "Nothing that envsift can take out");
        page.add(callout.detail(format!("Rotate it: {had}")));
    } else {
        let callout = Callout::new(Tone::Warn, "Rotate it first")
            .detail(format!(
                "Taking it out of these files does not make it safe again: {had}"
            ))
            .detail("A copy of each file is kept first. It holds the secret until you delete it.");
        page.add(callout);
    }
    page
}

/// What happened, and how to undo it.
fn done_page(done: &Done, still: &[PathBuf], home: &Path) -> Page {
    let mut page = Page::new();
    if let Some(folder) = &done.backup {
        let count: usize = done.changed.iter().map(|(_, count)| count).sum();
        let files = plural(done.changed.len(), "file");
        let (tone, title) = match count {
            0 => (Tone::Warn, "Nothing was taken out".to_owned()),
            _ => (Tone::Good, format!("Taken out of {files}, {}", places(count))),
        };
        let folder = folder.display().to_string();
        let copies = format!("Copies that still hold the secret are in {folder}.");
        let mut callout = Callout::new(tone, &title)
            .detail(copies)
            .detail("Delete that folder when you are sure.");
        if let Some(folder) = quote_name(&folder) {
            let restore = format!("envsift exposed --restore {folder}");
            callout = callout.next_step(&restore, "puts it back");
        }
        page.add(callout);
    }
    left_alone(&mut page, &done.skipped, Some(home));
    if !still.is_empty() {
        page.section("Still holds it", "");
        for path in still {
            page.line(display_path(path, home));
        }
        let why = "Written in a way that envsift cannot rewrite: delete these chats in the tool.";
        page.line(dim(why));
        page.end_section();
    }
    page.line(dim("Rotate it if you have not: the AI's provider already has it."));
    page
}

/// The files that were left as they were, with why.
fn left_alone(page: &mut Page, skipped: &[(PathBuf, String)], home: Option<&Path>) {
    if skipped.is_empty() {
        return;
    }
    page.section("Left alone", "");
    for (path, why) in skipped {
        let shown = match home {
            Some(home) => display_path(path, home),
            None => path.display().to_string(),
        };
        page.line(shown);
        page.line(dim(format!("  {why}")));
    }
    page.line(dim("Close the tool that uses them, then run it again."));
    page.end_section();
}
