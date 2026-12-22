//! The questions of `envsift setup` in a terminal. Everything goes to stderr, so `--json` output
//! on stdout stays clean.

use std::cell::RefCell;
use std::rc::Rc;

use envsift_core::rules::{known_var, rules};
use envsift_core::schema::ValueType;
use inquire::ui::RenderConfig;
use inquire::validator::Validation;
use inquire::{CustomUserError, InquireError, MultiSelect, Password, PasswordDisplayMode, Select};
use regex::Regex;
use regex_syntax::hir::literal::Extractor;
use zeroize::Zeroizing;

use super::plan::{Entry, Plan, State, can_be_random, description_for, docs_for};
use super::print;
use super::session::{Group, Prompter, Question, ReadyChoice, Reply};
use crate::error::CliError;
use crate::output::Output;
use crate::share::live_keys;
use crate::ui::{Page, Pairs, accent, dim, link, plural, prompt, stderr_width};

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

/// Columns that `inquire` puts in front of an option, and the last one, which stays free.
const OPTION_MARKS: usize = 6;

const WRITE: &str = "Write them";
const REVIEW: &str = "Go through them one by one";
const STOP: &str = "Stop and write nothing";

/// Asks with `inquire` prompts.
pub struct Terminal {
    output: Output,
    /// Whether the person knows that they can stop at any time.
    told: bool,
}

impl Terminal {
    /// `output` gets the text around the prompts.
    pub fn new(output: Output) -> Self {
        Self {
            output,
            told: false,
        }
    }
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
        let mut page = Page::new();
        let title = format!("Ready to write to {}", plan.file);
        page.section(&title, &plural(ready.len(), "value"));
        page.add(print::overview(plan, ready));
        self.output.aside(&page);
        self.output.note("");
        let question = format!("Write these to {}?", plan.file);
        let help = prompt::shown("↑↓ to move, enter to select");
        let answer = Select::new(&question, vec![WRITE, REVIEW, STOP])
            .without_filtering()
            .with_help_message(&help)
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
        let is_random = hidden && can_be_random(&entry.item);
        let help = prompt::shown(&help_text(entry, is_random));
        let item = entry.item.clone();
        let doubted = Rc::new(RefCell::new(Zeroizing::new(String::new())));
        let validator = move |input: &str| -> Result<Validation, CustomUserError> {
            let input = clean(&item.name, input);
            if input.is_empty() || input == BACK || (is_random && input == RANDOM) {
                return Ok(Validation::Valid);
            }
            if let Err(message) = item.validate(input) {
                return Ok(Validation::Invalid(message.into()));
            }
            // Whoever sees the doubt and presses enter again knows better.
            let last = doubted.replace(Zeroizing::new(input.to_owned()));
            Ok(match doubt(&item.name, input) {
                Some(why) if last.as_str() != input => {
                    Validation::Invalid(format!("{why}. Enter again uses it anyway").into())
                }
                _ => Validation::Valid,
            })
        };

        let answer = if hidden {
            let mut prompt = Password::new(&message)
                .without_confirmation()
                .with_display_mode(PasswordDisplayMode::Masked)
                .with_validator(validator)
                .with_help_message(&help);
            call_it_skipped(&mut prompt.render_config);
            prompt.prompt_skippable()
        } else {
            let mut prompt = inquire::Text::new(&message)
                .with_validator(validator)
                .with_help_message(&help);
            call_it_skipped(&mut prompt.render_config);
            prompt.prompt_skippable()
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
            RANDOM if is_random => Reply::Generate,
            value => Reply::Value(Zeroizing::new(value.to_owned())),
        })
    }

    fn groups(&mut self, plan: &Plan, groups: &[Group]) -> Result<Vec<usize>, CliError> {
        let count: usize = groups.iter().map(|group| group.entries.len()).sum();
        self.output.note("");
        self.output.note(&format!(
            "{count} more are blank; nothing says that the app needs them."
        ));
        // `inquire` breaks a line that is too long in the middle of a word.
        let width = stderr_width().saturating_sub(OPTION_MARKS);
        let options: Vec<String> = groups
            .iter()
            .map(|group| prompt::shown(&group_line(plan, group, width)))
            .collect();
        let help = prompt::shown("space: pick · enter: go on · type to search");
        let mut prompt = MultiSelect::new("Fill in any of these now?", options)
            .with_page_size(GROUP_ROWS)
            .with_help_message(&help);
        call_it_skipped(&mut prompt.render_config);
        let answer = prompt
            .with_formatter(&|picked| format!("{} picked", picked.len()))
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
    fn introduce(&mut self, question: &Question<'_>) {
        let entry = question.entry;
        if !self.told {
            self.told = true;
            self.output.note("");
            self.output
                .hint("Every answer is saved right away. Ctrl-C stops.");
        }
        self.output.note("");
        if let Some(heading) = question.heading {
            let mut page = Page::new();
            page.line(accent(heading));
            self.output.aside(&page);
        }
        let mut rows = Pairs::new();
        let heading = entry.item.section.as_deref();
        let description = description_for(&entry.item);
        if let Some(description) = description.filter(|text| Some(*text) != heading) {
            rows.row("About", shorten(description, MAX_DESCRIPTION));
        }
        match &entry.state {
            State::Needed(reason) => rows.row("Needed", reason),
            // The file itself offers its value as the suggestion.
            State::Set(file) if entry.proposal.is_none() => {
                rows.row("Set in", format!("{file}, which the app loads too"));
            }
            _ => {}
        }
        if entry.is_stand_in {
            rows.row("Stand-in", "the value from the example is no real key");
        }
        if let Some(docs) = docs_for(&entry.item) {
            rows.row("Get it", link(docs, docs));
        }
        if let Some((value, source)) = print::suggestion(entry) {
            let source = print::phrase(source);
            rows.row("Suggested", value + dim(format!("  {source}")));
        }
        let mut page = Page::new();
        page.add(rows);
        self.output.aside(&page);
    }
}

/// Esc leaves one question out here, which is not the same as cancelling.
fn call_it_skipped(look: &mut RenderConfig<'_>) {
    look.canceled_prompt_indicator.content = "skipped";
}

fn read<T>(answer: Result<Option<T>, InquireError>) -> Result<Answer<T>, CliError> {
    match answer {
        Err(InquireError::OperationInterrupted) => Ok(Answer::Stopped),
        answer => Ok(match prompt::answer(answer)? {
            Some(answer) => Answer::Given(answer),
            None => Answer::Skipped,
        }),
    }
}

/// What the value has to look like, and the keys that work.
fn help_text(entry: &Entry, is_random: bool) -> String {
    let mut parts = Vec::new();
    let item = &entry.item;
    if !item.choices.is_empty() {
        parts.push(format!("one of {}", item.choices.join(", ")));
    } else if item.value_type != ValueType::String {
        parts.push(item.value_type.to_string());
    }
    if entry.proposal.is_some() {
        parts.push("enter: use".to_owned());
        parts.push("esc: skip".to_owned());
    } else {
        parts.push("enter: skip".to_owned());
    }
    if is_random {
        parts.push(format!("{RANDOM}: random"));
    }
    parts.push(format!("{BACK}: back"));
    parts.push("ctrl-c: stop".to_owned());
    parts.join(" · ")
}

/// Why a value may be the wrong one for a well known variable. Providers change what their keys
/// look like, so this is never a reason to refuse one.
fn doubt(name: &str, value: &str) -> Option<String> {
    let format = known_var(name).and_then(|known| known.format.as_deref());
    let fits = |format: &str| Regex::new(format).is_ok_and(|format| format.is_match(value));
    if let Some(format) = format.filter(|format| !fits(format)) {
        return Some(match rules().provider_rule(name, value) {
            Some(rule) => format!("this looks like a {}", rule.label),
            None => usual(name, format),
        });
    }
    let is_live = !live_keys(std::iter::once((name, value))).is_empty();
    is_live.then(|| "this key works on live data, a test key is safer".to_owned())
}

/// What the values of a well known variable look like, from the pattern that they match: `NAME
/// usually starts with sk_live_ or sk_test_`.
fn usual(name: &str, format: &str) -> String {
    let texts = regex_syntax::parse(format).ok().and_then(|pattern| {
        // A class with more characters than this is no list of texts.
        let found = Extractor::new().limit_class(3).extract(&pattern);
        let texts = found.literals()?.iter();
        let texts = texts.map(|text| String::from_utf8_lossy(text.as_bytes()).into_owned());
        let texts: Vec<String> = texts.collect();
        let is_whole = found.is_exact() && format.ends_with('$');
        let has_all = texts.iter().all(|text| !text.is_empty());
        has_all.then_some((is_whole, texts))
    });
    let Some((is_whole, texts)) = texts else {
        return format!("this does not look like the usual {name}");
    };
    let verb = if is_whole {
        "is"
    } else if format.starts_with('^') {
        "starts with"
    } else {
        "contains"
    };
    let texts = match texts.split_last() {
        Some((last, more)) if !more.is_empty() => format!("{} or {last}", more.join(", ")),
        _ => texts.concat(),
    };
    format!("{name} usually {verb} {texts}")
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

/// `Stripe (12)  STRIPE_CLIENT_ID, STRIPE_PRIVATE_KEY …` in at most `width` characters. Without
/// names when the first one does not fit: a part of a name looks like another name.
fn group_line(plan: &Plan, group: &Group, width: usize) -> String {
    let names = group.entries.iter();
    let names: Vec<&str> = names
        .map(|at| plan.entries[*at].item.name.as_str())
        .collect();
    option_line(&group.title, &names, width)
}

fn option_line(title: &str, names: &[&str], width: usize) -> String {
    let count = format!(" ({})", names.len());
    // 2 for the ` …` of a title that is cut.
    let title = shorten(title, width.saturating_sub(count.len() + 2));
    let start = format!("{title}{count}");
    let room = width.saturating_sub(start.chars().count() + 4);
    let room = room.min(MAX_GROUP_NAMES);
    let first = names.first().map_or(0, |name| name.chars().count());
    if first > room {
        return start;
    }
    let names = shorten(&names.join(", "), room);
    format!("{start}  {names}")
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
    fn doubts_values_for_something_else() {
        let key = |start: &str| format!("{start}{}", "0123456789abcdef".repeat(2));
        let doubt = |name: &str, value: &str| doubt(name, value).unwrap_or_default();
        let publishable = doubt("STRIPE_SECRET_KEY", &key("pk_test_"));
        assert!(
            publishable.contains("test publishable key"),
            "{publishable}"
        );
        assert!(doubt("STRIPE_SECRET_KEY", &key("sk_live_")).contains("live data"));
        assert_eq!(doubt("STRIPE_SECRET_KEY", &key("sk_test_")), "");
        assert!(doubt("ANTHROPIC_API_KEY", "abc").contains("sk-ant-"));
        assert!(doubt("DATABASE_URL", "localhost").contains("DATABASE_URL"));
        assert_eq!(doubt("MY_OWN_VARIABLE", "anything"), "");
    }

    #[test]
    fn describes_a_format_in_words() {
        let cases = [
            ("^re_", "A usually starts with re_"),
            (
                "^(sk|rk)_(live|test)_[0-9A-Za-z]+$",
                "A usually starts with sk_live_, sk_test_, rk_live_ or rk_test_",
            ),
            (
                "^https?://\\S+$",
                "A usually starts with https:// or http://",
            ),
            ("^(true|false)$", "A usually is true or false"),
            ("BEGIN PRIVATE KEY", "A usually contains BEGIN PRIVATE KEY"),
            ("^[0-9a-f]{32}$", "this does not look like the usual A"),
        ];
        for (format, expected) in cases {
            assert_eq!(usual("A", format), expected);
        }
        // Nobody has to read a pattern.
        for known in envsift_core::rules::known_vars() {
            if let Some(format) = &known.format {
                let text = usual("", format);
                assert!(!text.contains(['\\', '[', '^', '*']), "{text}");
                assert!(text.len() < 120, "{text}");
            }
        }
    }

    #[test]
    fn an_option_fits_on_one_line() {
        let names = ["STRIPE_CLIENT_ID", "STRIPE_PRIVATE_KEY", "STRIPE_HOOK_ID"];
        let line = |title: &str, width: usize| option_line(title, &names, width);
        let all = "Stripe (3)  STRIPE_CLIENT_ID, STRIPE_PRIVATE_KEY …";
        assert_eq!(line("Stripe", 74), all);
        assert_eq!(line("Stripe", 34), "Stripe (3)  STRIPE_CLIENT_ID …");
        let heading = "Formbricks Experience Management Integration";
        for width in [30, 54, 74] {
            let line = line(heading, width);
            assert!(line.chars().count() <= width, "{line}");
            assert!(line.contains("(3)"), "{line}");
        }
    }

    #[test]
    fn an_option_shows_no_part_of_a_name() {
        let names = ["NEXT_PUBLIC_FORMBRICKS_ENVIRONMENT_ID", "FORMBRICKS_URL"];
        let line = |width: usize| option_line("Formbricks", &names, width);
        let first = "Formbricks (2)  NEXT_PUBLIC_FORMBRICKS_ENVIRONMENT_ID …";
        assert_eq!(line(first.chars().count()), first);
        assert_eq!(line(first.chars().count() - 1), "Formbricks (2)");
        assert_eq!(line(20), "Formbricks (2)");
    }

    #[test]
    fn shortens_long_text() {
        assert_eq!(shorten("short", 10), "short");
        assert_eq!(shorten("one, two, three", 10), "one, two …");
        assert_eq!(shorten("ünbrokenword", 4), "ünbr …");
    }
}
