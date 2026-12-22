//! `envsift --help`: commands grouped by what they are for, with examples.
//!
//! Descriptions come from the command tree. A command that is in none of the [`GROUPS`] is
//! listed under "More", and names without a command are skipped, so adding or removing a
//! command never breaks the help.

use std::error::Error;
use std::ffi::OsString;
use std::num::{IntErrorKind, ParseIntError};

use clap::builder::Styles;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Command, CommandFactory};

use crate::cli::Cli;
use crate::error::CliError;
use crate::ui::{self, Page, Pairs, Theme, Tone, accent, dim, strong};

const NAME: &str = "envsift";

/// How envsift is written, in help and in usage errors.
const USAGE: &str = "envsift <command> [options]";

/// Commands by purpose, in the order people need them.
const GROUPS: &[(&str, &[&str])] = &[
    ("Start here", &["ui"]),
    (
        "Understand",
        &["scan", "why", "report", "check", "drift", "fix", "trace"],
    ),
    ("Share", &["send", "open", "key", "team"]),
    ("AI agents", &["agent", "exec", "run", "mask", "mcp"]),
    ("Protect", &["exposed", "guard", "panic"]),
    ("Set up", &["setup", "completions", "telemetry"]),
];

/// Examples shown by `envsift --help`.
const START: &[Example] = &[
    ("envsift why DATABASE_URL", "where a value comes from"),
    ("envsift send --to octocat", "encrypt .env to a teammate"),
    (
        "envsift exec -- npm test",
        "let an agent use secrets unseen",
    ),
];

/// A command line and what it does.
type Example = (&'static str, &'static str);

/// Examples shown by `envsift <command> --help`.
const EXAMPLES: &[(&str, &[Example])] = &[
    (
        "scan",
        &[
            ("envsift scan", "every variable the project reads"),
            ("envsift scan --missing", "what is needed but not set"),
            ("envsift scan stripe --details", "every place that reads it"),
        ],
    ),
    (
        "why",
        &[
            ("envsift why DATABASE_URL", "for every app that reads it"),
            ("envsift why DATABASE_URL --app web", "for one app"),
            (
                "envsift why DATABASE_URL --mode production",
                "in a production build",
            ),
        ],
    ),
    (
        "report",
        &[
            ("envsift report", "open it in the browser"),
            ("envsift report --html report.html", "one file to share"),
            ("envsift report --app web", "only one app"),
        ],
    ),
    (
        "fix",
        &[
            ("envsift fix", "shows each change and asks"),
            ("envsift fix --yes", "makes the ones that only add names"),
            ("envsift fix --only example,turbo", "only these kinds"),
        ],
    ),
    (
        "check",
        &[
            ("envsift check --base main", "what this branch adds"),
            ("envsift check --app web", "only what one app runs"),
        ],
    ),
    (
        "drift",
        &[
            ("envsift drift", "every platform with a token"),
            ("envsift drift --vercel --env production", "one environment"),
            ("envsift drift --app web", "only where one app is deployed"),
        ],
    ),
    (
        "trace",
        &[
            ("envsift trace -- npm run dev", "who reads what at runtime"),
            ("envsift trace --save -- npm test", "allow what it saw"),
            (
                "envsift trace --check -- npm test",
                "fail CI on anything new",
            ),
            (
                "envsift trace --live --for 30s -- npm start",
                "watch a server for a while",
            ),
        ],
    ),
    (
        "send",
        &[
            ("envsift send --to octocat", "a link to your .env"),
            (
                "envsift send --to octocat --only 'STRIPE_*' --expires 7d",
                "a few variables, for a week",
            ),
            (
                "envsift send .env.staging --to octocat --out staging.age",
                "a file instead of a link",
            ),
        ],
    ),
    (
        "open",
        &[
            ("envsift open", "asks for the link"),
            (
                "envsift open staging.age --merge",
                "preview, then merge into your env files",
            ),
            (
                "envsift open staging.age --app web",
                "the same for an app of a monorepo",
            ),
        ],
    ),
    (
        "key",
        &[
            ("envsift key", "create your key, or show it"),
            ("envsift key publish", "let people send to your username"),
            ("envsift key check", "which of your keys are here"),
            (
                "envsift key backup ~/envsift-key.age",
                "a copy for another machine",
            ),
        ],
    ),
    (
        "agent",
        &[
            ("envsift agent status", "what agents can open here"),
            ("envsift agent init", "protect this project from agents"),
            (
                "envsift agent run -- claude",
                "an agent that cannot open env files",
            ),
            ("envsift agent log", "what agents ran"),
        ],
    ),
    (
        "exec",
        &[(
            "envsift exec -- npm test",
            "values go in, their output is hidden",
        )],
    ),
    (
        "mask",
        &[("envsift mask -- npm run dev", "hide secrets in the logs")],
    ),
    (
        "exposed",
        &[
            ("envsift exposed", "the usual places on this machine"),
            ("envsift exposed --ai", "what your AI tools have seen"),
            ("envsift exposed --roots work", "only env files in `work`"),
        ],
    ),
    (
        "guard",
        &[
            ("envsift guard install", "check every commit from now on"),
            ("envsift guard scan", "check every file of this repository"),
            (
                "envsift guard allow src/app.ts:12",
                "let a false finding through",
            ),
        ],
    ),
    (
        "panic",
        &[
            ("envsift panic", "find committed env files"),
            ("envsift panic --file .env", "only this file"),
        ],
    ),
    (
        "setup",
        &[
            ("envsift setup", "ask for what the app needs"),
            ("envsift setup --app web", "one app of a monorepo"),
            ("envsift setup --dry-run", "look first, change nothing"),
            ("envsift setup --yes", "write what needs no answer"),
        ],
    ),
];

/// The command tree with the EnvSift look.
pub fn command() -> Command {
    // Clap strips colors again when it prints to a stream without them.
    let theme = if Theme::stdout().has_color() {
        Theme::stdout()
    } else {
        Theme::stderr()
    };
    let width = ui::stdout_width();
    let command = Cli::command();
    let overview = overview(&command).render(theme, width);
    command
        .styles(styles(theme))
        .override_help(overview)
        .mut_subcommands(|command| match examples(command.get_name()) {
            Some(page) => command.after_help(page.render(theme, width)),
            None => command,
        })
}

/// A usage error in the form of every other error: what is wrong, the closest match, and how the
/// command is written. `args` are the arguments of the process.
pub fn usage_error(error: &clap::Error, args: &[OsString]) -> CliError {
    let mut tree = Cli::command();
    tree.build();
    let command = asked(&tree, args);
    let path = command.get_bin_name().unwrap_or(NAME);
    let usage = if path == NAME {
        USAGE.to_owned()
    } else {
        let usage = command.clone().render_usage().to_string();
        usage.trim_start_matches("Usage: ").trim().to_owned()
    };
    let (message, similar) = mistake(error, path, &usage);
    let similar: Vec<String> = similar.iter().map(|it| format!("`{it}`")).collect();
    let next = if similar.is_empty() {
        format!("run `{path} --help`")
    } else {
        format!("did you mean {}?", either(&similar))
    };
    let explained = CliError::Usage(message).next_step(next).usage(usage);
    let allowed = values(error, ContextKind::ValidValue);
    if !allowed.is_empty() {
        return explained.why(format!("it can be {}", either(&allowed)));
    }
    match error.source() {
        Some(error) => explained.why(reason(error)),
        None => explained,
    }
}

/// What is wrong, and what was probably meant, the closest match first.
fn mistake(error: &clap::Error, path: &str, usage: &str) -> (String, Vec<String>) {
    let first = |kind| values(error, kind).into_iter().next().unwrap_or_default();
    let argument = first(ContextKind::InvalidArg);
    match error.kind() {
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand | ErrorKind::MissingSubcommand => {
            (format!("`{path}` needs a command"), Vec::new())
        }
        ErrorKind::InvalidSubcommand => {
            let name = first(ContextKind::InvalidSubcommand);
            let message = if path == NAME {
                format!("there is no command `{name}`")
            } else {
                format!("`{path}` has no command `{name}`")
            };
            // Clap puts the most similar name last.
            let names = values(error, ContextKind::SuggestedSubcommand);
            let closest = names.iter().rev().take(2);
            let similar = closest.map(|name| format!("{path} {name}")).collect();
            (message, similar)
        }
        ErrorKind::UnknownArgument if argument.starts_with('-') => {
            if let Some(line) = option_of_a_command(error) {
                let message = format!("`{argument}` belongs after its command");
                return (message, vec![line]);
            }
            let message = format!("`{path}` has no option `{argument}`");
            (message, values(error, ContextKind::SuggestedArg))
        }
        ErrorKind::UnknownArgument => {
            // `envsift exec npm test` instead of `envsift exec -- npm test`.
            let runs_a_command = usage.contains(" -- ");
            let similar = runs_a_command.then(|| format!("{path} -- {argument}"));
            let message = format!("`{path}` does not take `{argument}`");
            (message, similar.into_iter().collect())
        }
        ErrorKind::MissingRequiredArgument => {
            let missing = values(error, ContextKind::InvalidArg).join(" and ");
            (format!("`{path}` needs {missing}"), Vec::new())
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let value = first(ContextKind::InvalidValue);
            let message = if value.is_empty() {
                format!("`{argument}` needs a value")
            } else {
                format!("`{value}` is not a value for `{argument}`")
            };
            (message, values(error, ContextKind::SuggestedValue))
        }
        ErrorKind::ArgumentConflict => {
            let others = values(error, ContextKind::PriorArg);
            let message = if others.is_empty() || others.contains(&argument) {
                format!("`{argument}` can only be given once")
            } else {
                format!("`{argument}` cannot be used with `{}`", others.join("`, `"))
            };
            (message, Vec::new())
        }
        ErrorKind::TooManyValues => (format!("`{argument}` does not take a value"), Vec::new()),
        _ => (first_paragraph(error), Vec::new()),
    }
}

/// Why a value was refused. Numbers get our words instead of the ones Rust and clap have:
/// `invalid digit found in string` and `99999 is not in 0..=65535`.
fn reason(error: &(dyn Error + 'static)) -> String {
    let number = error.downcast_ref::<ParseIntError>();
    let number = number.map(ParseIntError::kind);
    if let Some(IntErrorKind::InvalidDigit | IntErrorKind::Empty) = number {
        return "it must be a whole number".to_owned();
    }
    let text = error.to_string();
    let range = text.split_once(" is not in ").map(|(_, range)| range);
    match range.and_then(|range| range.split_once("..=")) {
        Some((low, high)) => format!("it must be a whole number from {low} to {high}"),
        None => text,
    }
}

/// What clap knows about an error.
fn values(error: &clap::Error, kind: ContextKind) -> Vec<String> {
    match error.get(kind) {
        Some(ContextValue::String(value)) => vec![value.clone()],
        Some(ContextValue::Strings(values)) => values.clone(),
        _ => Vec::new(),
    }
}

/// Whether `args` name a command.
pub fn names_a_command(args: &[OsString]) -> bool {
    let mut tree = Cli::command();
    tree.build();
    asked(&tree, args).get_name() != NAME
}

/// The command named in `args`, as far as the names are right.
fn asked<'a>(tree: &'a Command, args: &[OsString]) -> &'a Command {
    let mut command = tree;
    let mut args = args.iter().skip(1).take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        if arg == "-C" {
            let _folder = args.next();
        } else if arg != "help" && !arg.to_string_lossy().starts_with('-') {
            let Some(found) = command.find_subcommand(arg) else {
                break;
            };
            command = found;
        }
    }
    command
}

/// `envsift scan --details` when the option was given before its command. Clap only says so in
/// the text: `tip: 'scan --details' exists`.
fn option_of_a_command(error: &clap::Error) -> Option<String> {
    let text = error.render().to_string();
    let mut lines = text.lines().map(str::trim);
    lines.find_map(|line| {
        let option = line.strip_prefix("tip: '")?.strip_suffix("' exists")?;
        Some(format!("{NAME} {option}"))
    })
}

/// What clap says, for errors we have no words for: `error: <message>`, a blank line, details.
fn first_paragraph(error: &clap::Error) -> String {
    let text = error.render().to_string();
    let message = text.split("\n\n").next().unwrap_or_default();
    let message: Vec<&str> = message.lines().map(str::trim).collect();
    message.join(" ").trim_start_matches("error: ").to_owned()
}

/// `a, b or c`.
fn either(options: &[String]) -> String {
    match options {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} or {last}", first.join(", ")),
    }
}

fn styles(theme: Theme) -> Styles {
    Styles::plain()
        .header(theme.style(Tone::Accent))
        .usage(theme.style(Tone::Accent))
        .literal(theme.style(Tone::Strong))
        .placeholder(theme.style(Tone::Dim))
        .context(theme.style(Tone::Dim))
        .valid(theme.style(Tone::Good))
        .invalid(theme.style(Tone::Warn))
        .error(theme.style(Tone::Bad).bold())
}

fn examples(name: &str) -> Option<Page> {
    let (_, examples) = EXAMPLES.iter().find(|(command, _)| *command == name)?;
    let mut page = Page::new();
    page.section("Examples:", "");
    page.add(example_list(examples));
    Some(page)
}

fn example_list(examples: &[Example]) -> Pairs {
    let mut pairs = Pairs::new();
    for (line, what) in examples {
        pairs.entry(strong(line), dim(what));
    }
    pairs
}

/// The page `envsift --help` shows.
fn overview(command: &Command) -> Page {
    let mut page = Page::new();
    page.line(accent("envsift") + dim(format!(" {}", env!("CARGO_PKG_VERSION"))));
    if let Some(about) = command.get_about() {
        page.line(about.to_string());
    }
    page.add(accent("Usage:") + " " + USAGE);

    let known: Vec<&Command> = command
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .collect();
    let widest = known.iter().map(|command| command.get_name().len()).max();
    let widest = widest.unwrap_or_default();
    let list = |commands: Vec<&Command>| {
        let mut pairs = Pairs::new();
        for command in commands {
            let name = format!("{:<widest$}", command.get_name());
            let about = command.get_about().map(ToString::to_string);
            pairs.entry(strong(name), ui::marked(&about.unwrap_or_default()));
        }
        pairs
    };
    let mut grouped = Vec::new();
    for (title, names) in GROUPS {
        let find = |name: &&str| known.iter().find(|known| known.get_name() == *name);
        let commands: Vec<&Command> = names.iter().filter_map(find).copied().collect();
        if commands.is_empty() {
            continue;
        }
        grouped.extend(commands.iter().map(|command| command.get_name()));
        page.section(title, "");
        page.add(list(commands));
    }
    let rest = known.iter().copied();
    let rest: Vec<&Command> = rest
        .filter(|command| !grouped.contains(&command.get_name()))
        .collect();
    if !rest.is_empty() {
        page.section("More", "");
        page.add(list(rest));
    }

    page.section("Options for every command", "");
    page.add(options(command));
    page.section("Examples", "");
    page.add(example_list(START));
    page.end_section();
    page.add(ui::next_step(
        "envsift help <command>",
        "options and examples of one command",
    ));
    page
}

fn options(command: &Command) -> Pairs {
    let mut pairs = Pairs::new();
    for option in command
        .get_arguments()
        .filter(|option| !option.is_hide_set())
    {
        let short = option.get_short().map(|short| format!("-{short}"));
        let long = option.get_long().map(|long| format!("--{long}"));
        let names: Vec<String> = short.into_iter().chain(long).collect();
        let mut key = strong(names.join(", "));
        if option.get_action().takes_values() {
            for name in option.get_value_names().unwrap_or_default() {
                key += dim(format!(" <{name}>"));
            }
        }
        let help = option.get_help().map(ToString::to_string);
        pairs.entry(key, help.unwrap_or_default());
    }
    pairs.entry(strong("-h, --help"), "Print help");
    pairs.entry(strong("-V, --version"), "Print the version");
    pairs
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn styled_command_tree_is_valid() {
        command().debug_assert();
    }

    #[test]
    fn lists_every_command_once() {
        let command = Cli::command();
        let help = overview(&command).to_plain(80);
        let shown = command.get_subcommands().filter(|it| !it.is_hide_set());
        for command in shown {
            let row = format!("\n  {} ", command.get_name());
            assert_eq!(help.matches(&row).count(), 1, "{row}{help}");
        }
    }

    #[test]
    fn fits_the_terminal() {
        for width in [40, 60, 80, 120] {
            let help = overview(&Cli::command()).to_plain(width);
            for line in help.lines() {
                assert!(line.chars().count() <= width, "{width}: {line}");
            }
        }
    }

    #[test]
    fn examples_are_valid() {
        let examples = EXAMPLES.iter().flat_map(|(_, examples)| *examples);
        for (line, _) in examples.chain(START) {
            let parsed = Cli::try_parse_from(line.split(' '));
            assert!(parsed.is_ok(), "{line}: {:?}", parsed.err());
        }
    }

    fn explain(line: &str) -> (String, crate::error::Advice) {
        let args: Vec<OsString> = line.split(' ').map(OsString::from).collect();
        let error = command().try_get_matches_from(&args).unwrap_err();
        let error = usage_error(&error, &args);
        assert_eq!(error.exit_code(), 2);
        (error.message(), error.advice())
    }

    #[test]
    fn explains_usage_errors() {
        let cases = [
            (
                "envsift scn",
                "there is no command `scn`",
                "did you mean `envsift scan` or `envsift send`?",
            ),
            (
                "envsift -C scan agent grnt",
                "`envsift agent` has no command `grnt`",
                "did you mean `envsift agent grant` or `envsift agent run`?",
            ),
            (
                "envsift scan --detials",
                "`envsift scan` has no option `--detials`",
                "did you mean `--details`?",
            ),
            (
                "envsift --details scan",
                "`--details` belongs after its command",
                "did you mean `envsift scan --details`?",
            ),
            (
                "envsift report extra",
                "`envsift report` does not take `extra`",
                "run `envsift report --help`",
            ),
            (
                "envsift exec npm test",
                "`envsift exec` does not take `npm`",
                "did you mean `envsift exec -- npm`?",
            ),
            (
                "envsift completions",
                "`envsift completions` needs <SHELL>",
                "run `envsift completions --help`",
            ),
            (
                "envsift completions fsh",
                "`fsh` is not a value for `<SHELL>`",
                "did you mean `fish`?",
            ),
            (
                "envsift report --port abc",
                "`abc` is not a value for `--port <N>`",
                "run `envsift report --help`",
            ),
            (
                "envsift scan -q --verbose",
                "`--quiet` cannot be used with `--verbose`",
                "run `envsift scan --help`",
            ),
            (
                "envsift --quiet=1 scan",
                "`--quiet` does not take a value",
                "run `envsift scan --help`",
            ),
            (
                "envsift --json",
                "`envsift` needs a command",
                "run `envsift --help`",
            ),
        ];
        for (line, message, next) in cases {
            let (found, advice) = explain(line);
            assert_eq!(found, message, "{line}");
            assert_eq!(advice.next.as_deref(), Some(next), "{line}");
        }
    }

    #[test]
    fn shows_allowed_values_and_the_usage() {
        let (_, advice) = explain("envsift completions fsh");
        let allowed = "it can be bash, elvish, fish, powershell or zsh";
        assert_eq!(advice.why.as_deref(), Some(allowed));
        let usage = "envsift completions [OPTIONS] <SHELL>";
        assert_eq!(advice.usage.as_deref(), Some(usage));
        let (_, advice) = explain("envsift scn");
        assert_eq!(advice.usage.as_deref(), Some(USAGE));
    }

    #[test]
    fn says_what_a_number_must_be() {
        let whole = "it must be a whole number";
        let port = "it must be a whole number from 0 to 65535";
        let cases = [
            ("envsift report --port abc", whole),
            ("envsift report --port=", whole),
            ("envsift report --port 99999", port),
        ];
        for (line, why) in cases {
            let (_, advice) = explain(line);
            assert_eq!(advice.why.as_deref(), Some(why), "{line}");
        }
    }
}
