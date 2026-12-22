//! The questions of `envsift setup` in a terminal. Everything goes to stderr, so `--json` output
//! on stdout stays clean.

use envsift_core::schema::ValueType;
use inquire::validator::Validation;
use inquire::{
    CustomUserError, InquireError, MultiSelect, Password, PasswordDisplayMode, Select, Text,
};
use owo_colors::OwoColorize;
use zeroize::Zeroizing;

use super::plan::{Entry, Plan, State, description_for, docs_for};
use super::print;
use super::session::{Group, Prompter, Question, ReadyChoice, Reply};
use crate::error::CliError;
use crate::output::Output;
use crate::share::{failed, note};

/// Typed instead of a value to go back one question.
const BACK: &str = "<";

/// Typed instead of a secret to get a random one.
const RANDOM: &str = "gen";

/// Longest part of a description shown above a question, in characters.
const MAX_DESCRIPTION: usize = 240;

/// Groups shown at once.
const GROUP_ROWS: usize = 12;

/// Longest list of names next to a group, in characters.
const MAX_GROUP_NAMES: usize = 48;

const WRITE: &str = "Write them";
const REVIEW: &str = "Go through them one by one";
const STOP: &str = "Stop and write nothing";

/// Asks with `inquire` prompts.
pub struct Terminal {
    /// Where the text around the prompts goes.
    pub output: Output,
}

/// What a prompt returned.
enum Answer<T> {
    Given(T),
    /// Esc.
    Skipped,
    /// Ctrl-C.
    Stopped,
}

impl Prompter for Terminal {
    fn ready(&mut self, plan: &Plan, ready: &[usize]) -> Result<ReadyChoice, CliError> {
        note(self.output, "");
        for line in print::ready_lines(plan, ready, false) {
            note(self.output, &line);
        }
        note(self.output, "");
        let question = format!("Write these to {}?", plan.file);
        let answer = Select::new(&question, vec![WRITE, REVIEW, STOP])
            .without_filtering()
            .prompt_skippable();
        Ok(match read(answer)? {
            Answer::Given(WRITE) => ReadyChoice::Write,
            Answer::Given(REVIEW) => ReadyChoice::Review,
            _ => ReadyChoice::Stop,
        })
    }

    fn question(&mut self, question: &Question<'_>) -> Result<Reply, CliError> {
        self.introduce(question);
        let entry = question.entry;
        let (position, total) = question.position;
        let message = format!("[{position}/{total}] {}", entry.item.name);
        let hidden = entry.hides_input();
        let help = help_text(entry, hidden);
        let item = entry.item.clone();
        let validator = move |input: &str| -> Result<Validation, CustomUserError> {
            let input = clean(&item.name, input);
            let command = input.is_empty() || input == BACK || (hidden && input == RANDOM);
            Ok(match item.validate(input) {
                Err(message) if !command => Validation::Invalid(message.into()),
                _ => Validation::Valid,
            })
        };

        let answer = if hidden {
            Password::new(&message)
                .without_confirmation()
                .with_display_mode(PasswordDisplayMode::Masked)
                .with_validator(validator)
                .with_help_message(&help)
                .prompt_skippable()
        } else {
            Text::new(&message)
                .with_validator(validator)
                .with_help_message(&help)
                .prompt_skippable()
        };
        let answer = match read(answer)? {
            Answer::Given(answer) => Zeroizing::new(answer),
            Answer::Skipped => return Ok(Reply::Skip),
            Answer::Stopped => return Ok(Reply::Stop),
        };
        Ok(match clean(&entry.item.name, &answer) {
            "" if entry.proposal.is_some() => Reply::Accept,
            "" => Reply::Skip,
            BACK => Reply::Back,
            RANDOM if hidden => Reply::Generate,
            value => Reply::Value(Zeroizing::new(value.to_owned())),
        })
    }

    fn groups(&mut self, plan: &Plan, groups: &[Group]) -> Result<Vec<usize>, CliError> {
        let count: usize = groups.iter().map(|group| group.entries.len()).sum();
        note(self.output, "");
        note(
            self.output,
            &format!("{count} more are blank, and nothing says that the app needs them."),
        );
        let options: Vec<String> = groups.iter().map(|group| group_line(plan, group)).collect();
        let answer = MultiSelect::new("Fill in any of these now?", options)
            .with_page_size(GROUP_ROWS)
            .with_formatter(&|picked| format!("{} picked", picked.len()))
            .with_help_message("space: pick · enter: go on · type to search")
            .raw_prompt_skippable();
        Ok(match read(answer)? {
            Answer::Given(picked) => picked.into_iter().map(|option| option.index).collect(),
            Answer::Skipped | Answer::Stopped => Vec::new(),
        })
    }
}

impl Terminal {
    /// What to know before answering: the group, what the variable is for, why the app needs it,
    /// where to get a value and which one is suggested.
    fn introduce(&self, question: &Question<'_>) {
        let entry = question.entry;
        note(self.output, "");
        if let Some(heading) = question.heading {
            note(self.output, &heading.bold().to_string());
        }
        let heading = entry.item.section.as_deref();
        let description = description_for(&entry.item);
        if let Some(description) = description.filter(|text| Some(*text) != heading) {
            let text = shorten(description, MAX_DESCRIPTION);
            note(self.output, &text.dimmed().to_string());
        }
        match &entry.state {
            State::Needed(reason) => {
                note(self.output, &format!("{} {reason}", "needed:".yellow()));
            }
            // The file itself offers its value as the suggestion.
            State::Set(file) if entry.proposal.is_none() => {
                note(
                    self.output,
                    &format!("set in {file}, which is loaded over this file"),
                );
            }
            _ => {}
        }
        if let Some(docs) = docs_for(&entry.item) {
            note(self.output, &format!("get it: {}", docs.cyan()));
        }
        if let Some(suggestion) = print::suggestion(entry) {
            note(
                self.output,
                &format!("{} {suggestion}", "suggested:".green()),
            );
        }
    }
}

fn read<T>(answer: Result<Option<T>, InquireError>) -> Result<Answer<T>, CliError> {
    match answer {
        Ok(Some(answer)) => Ok(Answer::Given(answer)),
        Ok(None) => Ok(Answer::Skipped),
        Err(InquireError::OperationInterrupted) => Ok(Answer::Stopped),
        Err(InquireError::IO(source)) => Err(CliError::io("reading the answer", source)),
        Err(other) => Err(failed("prompt", other.to_string())),
    }
}

/// The keys that work, and what the value has to look like.
fn help_text(entry: &Entry, hidden: bool) -> String {
    let mut parts = Vec::new();
    let item = &entry.item;
    if !item.choices.is_empty() {
        parts.push(format!("one of {}", item.choices.join(", ")));
    } else if item.value_type != ValueType::String {
        parts.push(item.value_type.to_string());
    }
    if entry.proposal.is_some() {
        parts.push("enter: use it".to_owned());
        parts.push("esc: skip".to_owned());
    } else {
        parts.push("enter: skip".to_owned());
    }
    if hidden {
        parts.push(format!("{RANDOM}: random value"));
    }
    parts.push(format!("{BACK}: back"));
    parts.push("ctrl-c: stop, answers are saved".to_owned());
    parts.join(" · ")
}

/// The value in what was typed or pasted: without spaces around it, without `NAME=` in front of
/// it and without quotes around it.
fn clean<'a>(name: &str, input: &'a str) -> &'a str {
    let input = input.trim();
    let value = input
        .strip_prefix(name)
        .and_then(|rest| rest.trim_start().strip_prefix('='))
        .map_or(input, str::trim);
    ['"', '\'']
        .iter()
        .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
        .unwrap_or(value)
}

/// `Stripe (12)  STRIPE_CLIENT_ID, STRIPE_PRIVATE_KEY, ...`.
fn group_line(plan: &Plan, group: &Group) -> String {
    let names: Vec<&str> = group
        .entries
        .iter()
        .map(|at| plan.entries[*at].item.name.as_str())
        .collect();
    format!(
        "{} ({})  {}",
        group.title,
        names.len(),
        shorten(&names.join(", "), MAX_GROUP_NAMES)
    )
}

/// The start of a long text, cut after a whole word.
fn shorten(text: &str, max: usize) -> String {
    let Some((end, _)) = text.char_indices().nth(max) else {
        return text.to_owned();
    };
    let cut = text[..end].rfind(' ').unwrap_or(end);
    format!("{} …", text[..cut].trim_end_matches([' ', ',']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_pasted_values() {
        let cases = [
            ("  abc \n", "abc"),
            ("API_KEY=abc", "abc"),
            ("API_KEY = \"a b\"", "a b"),
            ("'abc'", "abc"),
            ("API_KEY_ABC", "API_KEY_ABC"),
            ("a=b", "a=b"),
            ("\"", "\""),
        ];
        for (input, expected) in cases {
            assert_eq!(clean("API_KEY", input), expected, "{input}");
        }
    }

    #[test]
    fn shortens_long_text() {
        assert_eq!(shorten("short", 10), "short");
        assert_eq!(shorten("one, two, three", 10), "one, two …");
        assert_eq!(shorten("ünbrokenword", 4), "ünbr …");
    }
}
