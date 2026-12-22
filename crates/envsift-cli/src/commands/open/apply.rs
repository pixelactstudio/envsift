//! Merging opened values into env files: every variable into the file that the app takes it from,
//! after a preview with the names per file.

use std::path::Path;

use envsift_core::parser::parse;
use serde::Serialize;
use zeroize::Zeroizing;

use super::{Signature, keep_out_of_git, not_env};
use crate::commands::Context;
use crate::commands::setup::{AppFiles, Place};
use crate::error::CliError;
use crate::share::files::{check_link, read_optional, shown, write_private};
use crate::share::merge::{self, MergePlan};
use crate::share::prompt::{choose, confirm};
use crate::share::{is_cut_key, live_keys, note};
use crate::ui::{Page, Text, Tone, dim, plural, prompt};

/// Answers to which changes to make.
const NEW_ONLY: &str = "Only add the new ones";
const CHOOSE: &str = "Choose which ones";
const STOP: &str = "Stop, write nothing";

/// Most names in a question.
const MAX_NAMED: usize = 4;

/// Names and values.
pub type Values = Vec<(String, Zeroizing<String>)>;

/// The variables that belong in one file.
pub struct Part {
    place: Place,
    values: Values,
    plan: MergePlan,
    /// Files in git that would have got some of the values.
    instead_of: Vec<String>,
}

/// What was written to one file.
#[derive(Serialize)]
pub struct Written {
    pub file: String,
    #[serde(flatten)]
    pub plan: MergePlan,
}

impl Part {
    fn file(&self) -> String {
        shown(&self.place.file)
    }

    fn drop_changes(&mut self) {
        self.plan.added.clear();
        self.plan.changed.clear();
    }
}

/// Sorts the values by the file that they belong in, and compares them with what is there.
pub fn parts(files: &AppFiles, values: Values) -> Result<Vec<Part>, CliError> {
    let mut parts: Vec<Part> = Vec::new();
    for (name, value) in values {
        let place = files.place_of(&name, &value);
        let at = parts.iter().position(|part| part.place.file == place.file);
        let at = at.unwrap_or_else(|| {
            parts.push(Part {
                place: place.clone(),
                values: Vec::new(),
                plan: MergePlan::default(),
                instead_of: Vec::new(),
            });
            parts.len() - 1
        });
        let part = &mut parts[at];
        part.place.is_public |= place.is_public;
        if let Some(public) = place.instead_of.as_deref().map(shown) {
            if !part.instead_of.contains(&public) {
                part.instead_of.push(public);
            }
        }
        part.values.push((name, value));
    }
    for part in &mut parts {
        part.plan = merge::plan(&read(&part.place.file)?, &part.values);
    }
    Ok(parts)
}

/// The files with changes, for a sentence: `.env.local and .env`.
pub fn file_names(parts: &[Part]) -> String {
    let changed: Vec<String> = parts
        .iter()
        .filter(|part| part.plan.has_changes())
        .map(Part::file)
        .collect();
    changed.join(" and ")
}

/// What changes in all files together.
pub fn total<'a>(plans: impl Iterator<Item = &'a MergePlan>) -> MergePlan {
    let mut total = MergePlan::default();
    let mut only_there = Vec::new();
    for plan in plans {
        total.added.extend_from_slice(&plan.added);
        total.changed.extend_from_slice(&plan.changed);
        total.same.extend_from_slice(&plan.same);
        only_there.extend_from_slice(&plan.local_only);
    }
    let known = [&total.added, &total.changed, &total.same];
    only_there.retain(|name| !known.iter().any(|names| names.contains(name)));
    only_there.sort();
    only_there.dedup();
    total.local_only = only_there;
    total
}

/// What the changes of all parts come to: `2 new, 1 changed, 0 same`.
pub fn summary(parts: &[Part]) -> String {
    total(parts.iter().map(|part| &part.plan)).summary()
}

/// The values that can be merged. A key with only its first line must not take the place of a
/// whole one.
pub fn whole_values(ctx: &Context, text: &str) -> Result<Values, CliError> {
    let mut values = parse(text).into_pairs();
    if values.is_empty() {
        return Err(not_env().next_step("use `--print` or `--write <file>`"));
    }
    let cut = values.iter().filter(|(_, value)| is_cut_key(value));
    let cut: Vec<String> = cut.map(|(name, _)| name.clone()).collect();
    if cut.is_empty() {
        return Ok(values);
    }
    values.retain(|(name, _)| !cut.contains(name));
    let cut = cut.join(", ");
    let ask = "ask the sender to put the key in double quotes and to send it again";
    if values.is_empty() {
        let message = format!("only the first line of the key in {cut} could be merged");
        return Err(CliError::failed("cut_key", message)
            .why("the sender's file has the key without quotes")
            .next_step(ask));
    }
    ctx.output.warn(&format!(
        "{cut} is left out: without quotes, only the first line of the key would arrive. If you \
         need it, {ask}."
    ));
    Ok(values)
}

/// Shows what changes, asks, and merges. Returns what it wrote.
pub fn merge_into(
    ctx: &Context,
    files: &AppFiles,
    mut parts: Vec<Part>,
    signature: Signature,
    yes: bool,
) -> Result<Vec<Written>, CliError> {
    if !ctx.output.is_json() {
        ctx.output.page(&preview(&parts));
    }
    if !parts.iter().any(|part| part.plan.has_changes()) {
        let names: Vec<String> = parts.iter().map(Part::file).collect();
        let verb = if names.len() == 1 { "is" } else { "are" };
        let names = names.join(" and ");
        note(ctx.output, &format!("{names} {verb} up to date."));
        return Ok(Vec::new());
    }
    spare_public_files(ctx, &mut parts, yes)?;
    let mut picked = pick_changes(&parts, yes)?;
    if signature != Signature::Verified {
        keep_unless_sure(ctx, &parts, &mut picked, signature, yes)?;
    }
    if picked.is_empty() {
        note(ctx.output, "Nothing written.");
        return Ok(Vec::new());
    }
    parts.retain_mut(|part| {
        let same = &part.plan.same;
        let is_wanted = |name: &String| picked.contains(name);
        let has_changes = part.values.iter().any(|(name, _)| is_wanted(name));
        part.values
            .retain(|(name, _)| is_wanted(name) || same.contains(name));
        has_changes
    });
    if !files.is_named {
        for part in &parts {
            check_link(&files.root, &part.place.file, !yes && prompt::interactive())?;
        }
    }

    // Every text before the first file: when one of them cannot hold a value, none is written.
    let mut texts = Vec::new();
    for part in &parts {
        // The file may have changed while the question was open.
        let current = read(&part.place.file)?;
        let plan = merge::plan(&current, &part.values);
        texts.push((merge::apply(&current, &part.values)?, plan));
    }
    let mut written = Vec::new();
    for (part, (text, plan)) in parts.iter().zip(texts) {
        let file = &part.place.file;
        keep_out_of_git(ctx, &files.root, file)?;
        write_private(file, text.as_bytes())?;
        if !ctx.output.is_json() {
            let done = format!("Merged into {} ({})", shown(file), plan.summary());
            ctx.output.success(&done);
        }
        written.push(Written {
            file: file.display().to_string(),
            plan,
        });
    }
    let values = parts.iter().flat_map(|part| &part.values);
    let values = values
        .filter(|(name, _)| picked.contains(name))
        .map(|(name, value)| (name.as_str(), value.as_str()));
    let live = live_keys(values);
    if !live.is_empty() {
        ctx.output.warn(&format!(
            "{} works on live data. Use a test key on a developer's machine.",
            live.join(", ")
        ));
    }
    if files.is_named {
        for part in &parts {
            warn_about_stronger(ctx, &part.place.file, &picked);
        }
    }
    Ok(written)
}

/// Says when another file wins over the one that a person named, so that the values there have no
/// effect.
fn warn_about_stronger(ctx: &Context, file: &Path, names: &[String]) {
    // Without a project around it there is nothing to say.
    let Ok(app) = AppFiles::of(ctx, None) else {
        return;
    };
    for (stronger, name) in app.stronger_than(file, names) {
        let stronger = shown(&stronger);
        let file = shown(file);
        ctx.output.warn(&format!(
            "{name} in {stronger} wins over the one in {file}. `--merge` without a name changes \
             the one that wins."
        ));
    }
}

/// The text of an env file, empty when there is none.
fn read(path: &Path) -> Result<Zeroizing<String>, CliError> {
    Ok(Zeroizing::new(read_optional(path)?.unwrap_or_default()))
}

/// The names that are new, that change and that stay, with a sign for each, below their file.
fn preview(parts: &[Part]) -> Page {
    let mut page = Page::new();
    for part in parts {
        let place = if part.place.is_public {
            ", in git"
        } else {
            ""
        };
        page.section(&part.file(), &format!("{}{place}", part.plan.summary()));
        for (tone, sign, names) in [
            (Tone::Good, "+ ", &part.plan.added),
            (Tone::Warn, "~ ", &part.plan.changed),
            (Tone::Dim, "= ", &part.plan.same),
        ] {
            if !names.is_empty() {
                page.line(Text::toned(tone, sign) + names.join(", "));
            }
        }
        if !part.instead_of.is_empty() {
            let public = part.instead_of.join(" and ");
            page.line(dim(format!("instead of {public}, which is in git")));
        }
    }
    page
}

/// Asks before values go into a file that is in git, where everybody who can read the repository
/// gets them. `yes` does not answer that: the file has to be named.
fn spare_public_files(ctx: &Context, parts: &mut [Part], yes: bool) -> Result<(), CliError> {
    let mut spared = Vec::new();
    let is_asked = !yes && prompt::interactive();
    for part in &mut *parts {
        if !part.place.is_public || !part.plan.has_changes() {
            continue;
        }
        let file = part.file();
        let names = [part.plan.added.as_slice(), &part.plan.changed].concat();
        let names = names.join(", ");
        if is_asked {
            let question =
                format!("{file} is in git, so {names} would be committed. Write there anyway?");
            if !prompt::confirm(&question, false)? {
                part.drop_changes();
            }
            continue;
        }
        part.drop_changes();
        spared.push((file, names));
    }
    if spared.is_empty() {
        return Ok(());
    }
    let ask = "name the file with `--merge` to write there anyway";
    if parts.iter().any(|part| part.plan.has_changes()) {
        for (file, names) in spared {
            ctx.output
                .warn(&format!("{names} is left out: {file} is in git. {ask}."));
        }
        return Ok(());
    }
    let files: Vec<String> = spared.into_iter().map(|(file, _)| file).collect();
    let files = files.join(" and ");
    Err(
        CliError::failed("in_git", format!("{files} is in git, so nothing was written"))
            .why("the values would be committed")
            .next_step(format!(
                "take the file out of git with `git rm --cached`, or {ask}"
            )),
    )
}

/// Asks once more before values that are there get replaced by ones that anybody can have sent. The
/// new ones stay picked.
fn keep_unless_sure(
    ctx: &Context,
    parts: &[Part],
    picked: &mut Vec<String>,
    signature: Signature,
    yes: bool,
) -> Result<(), CliError> {
    let replaced = |name: &String| parts.iter().any(|part| part.plan.changed.contains(name));
    let names: Vec<String> = picked
        .iter()
        .filter(|name| replaced(name))
        .cloned()
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let why = if signature == Signature::Unsigned {
        "Nobody signed this"
    } else {
        "The signature could not be checked"
    };
    let what = if names.len() > MAX_NAMED {
        format!("the {} values that you have", names.len())
    } else {
        format!("your value of {}", names.join(", "))
    };
    if yes {
        ctx.output.warn(&format!("{why}. It replaces {what}."));
    } else if !prompt::confirm(&format!("{why}. Replace {what}?"), false)? {
        picked.retain(|name| !names.contains(name));
    }
    Ok(())
}

/// Asks which changes to make. `yes` makes all of them.
fn pick_changes(parts: &[Part], yes: bool) -> Result<Vec<String>, CliError> {
    let plan = total(parts.iter().map(|part| &part.plan));
    let changes = [plan.added.as_slice(), &plan.changed].concat();
    if changes.is_empty() {
        return Ok(changes);
    }
    let question = format!("Merge into {}?", file_names(parts));
    if yes || !prompt::interactive() {
        return Ok(if confirm(&question, yes)? {
            changes
        } else {
            Vec::new()
        });
    }
    let mut options = vec![format!("Merge {}", plural(changes.len(), "variable"))];
    if !plan.added.is_empty() && !plan.changed.is_empty() {
        options.push(NEW_ONLY.to_owned());
    }
    if changes.len() > 1 {
        options.push(CHOOSE.to_owned());
    }
    options.push(STOP.to_owned());
    Ok(match prompt::select(&question, options)?.as_str() {
        NEW_ONLY => plan.added,
        CHOOSE => {
            let rows = changes.iter().enumerate().map(|(at, name)| {
                let sign = if at < plan.added.len() { '+' } else { '~' };
                format!("{sign} {name}")
            });
            let picked = choose("Which ones do you want to merge?", rows.collect())?;
            picked.into_iter().map(|at| changes[at].clone()).collect()
        }
        STOP => Vec::new(),
        _ => changes,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn part(file: &str, added: &[&str], changed: &[&str]) -> Part {
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Part {
            place: Place {
                file: PathBuf::from(file),
                is_public: false,
                instead_of: None,
            },
            values: Vec::new(),
            plan: MergePlan {
                added: names(added),
                changed: names(changed),
                ..MergePlan::default()
            },
            instead_of: Vec::new(),
        }
    }

    #[test]
    fn previews_every_name_with_a_sign_below_its_file() {
        let mut public = part(".env.development", &[], &["D"]);
        public.place.is_public = true;
        let mut local = part(".env.local", &["E"], &[]);
        local.instead_of = vec![".env.test".into()];
        let parts = [part(".env", &["A", "B"], &["C"]), public, local];
        assert_eq!(
            preview(&parts).to_plain(80).trim_end(),
            ".env  2 new, 1 changed, 0 same\n  + A, B\n  ~ C\n\n\
             .env.development  0 new, 1 changed, 0 same, in git\n  ~ D\n\n\
             .env.local  1 new, 0 changed, 0 same\n  + E\n  instead of .env.test, which is in git"
        );
        assert_eq!(summary(&parts), "3 new, 2 changed, 0 same");
        assert_eq!(
            file_names(&parts),
            ".env and .env.development and .env.local"
        );
    }
}
