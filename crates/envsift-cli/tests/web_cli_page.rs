//! The command reference on the website (`/cli`) matches the command tree, so that it cannot go
//! stale: every command is listed, and nothing listed has gone or changed its options.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use clap::{Arg, Command, CommandFactory, Parser};
use envsift_cli::cli::Cli;
use serde::Deserialize;

const PAGE: &str = include_str!("../../../apps/web/src/data/cli-commands.json");

/// Commands that are being removed, so the page no longer lists them.
const LEAVING: &[&str] = &["chaos"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    global_flags: Vec<Flag>,
    commands: Vec<Entry>,
}

#[derive(Deserialize)]
struct Flag {
    flag: String,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    usage: String,
    example: String,
}

impl Entry {
    /// The command names this entry documents: its own, and the choices of `<a|b|c>`.
    fn covers(&self) -> Vec<String> {
        let mut names = vec![self.name.clone()];
        let rest = self.usage.strip_prefix(&format!("envsift {} <", self.name));
        if let Some((choices, _)) = rest.and_then(|rest| rest.split_once('>')) {
            let choices = choices.split('|');
            names.extend(choices.map(|choice| format!("{} {choice}", self.name)));
        }
        names
    }
}

fn page() -> Page {
    serde_json::from_str(PAGE).unwrap()
}

/// Every command a person can run, such as `team add`. Hidden ones are not offered.
fn runnable(command: &Command, prefix: &str, found: &mut Vec<String>) {
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let name = format!("{prefix}{}", sub.get_name());
        if sub.has_subcommands() {
            runnable(sub, &format!("{name} "), found);
        }
        // `key` runs without a subcommand, `team` does not.
        if !sub.has_subcommands() || !sub.is_subcommand_required_set() {
            found.push(name);
        }
    }
}

/// The command named `name`, and the options it takes from itself and from its parents.
fn find<'a>(tree: &'a Command, name: &str) -> (&'a Command, Vec<&'a Arg>) {
    let mut command = tree;
    let mut options: Vec<&Arg> = tree.get_arguments().collect();
    for word in name.split(' ') {
        options.extend(command.get_arguments().filter(|arg| arg.is_global_set()));
        command = command
            .find_subcommand(word)
            .filter(|command| !command.is_hide_set())
            .unwrap_or_else(|| panic!("/cli lists `{name}`, which is not a command"));
    }
    options.extend(command.get_arguments());
    (command, options)
}

/// The words before the command that `envsift exec` and friends run, or a shell redirection.
fn own_words(line: &str) -> Vec<&str> {
    let line = line.split(" -- ").next().unwrap_or(line);
    let line = line.split(" > ").next().unwrap_or(line);
    line.split(' ').collect()
}

/// The long options written in `line`, without brackets: `[--env` gives `env`.
fn long_options(line: &str) -> Vec<&str> {
    let words = own_words(line).into_iter();
    let options = words.filter_map(|word| word.trim_start_matches('[').strip_prefix("--"));
    options
        .map(|option| option.trim_end_matches([']', '.']))
        .collect()
}

#[test]
fn every_command_is_on_the_page() {
    let listed: BTreeSet<String> = page().commands.iter().flat_map(Entry::covers).collect();
    let mut commands = Vec::new();
    runnable(&Cli::command(), "", &mut commands);
    let missing: Vec<&String> = commands
        .iter()
        .filter(|name| !LEAVING.contains(&name.split(' ').next().unwrap_or_default()))
        .filter(|name| !listed.contains(*name))
        .collect();
    assert_eq!(
        missing,
        [] as [&String; 0],
        "add these to apps/web/src/data/cli-commands.json"
    );
}

#[test]
fn the_page_only_shows_what_exists() {
    let tree = Cli::command();
    for entry in page().commands {
        let (_, options) = find(&tree, &entry.name);
        for line in [&entry.usage, &entry.example] {
            assert!(
                line.starts_with(&format!("envsift {}", entry.name)),
                "{line}"
            );
            for option in long_options(line) {
                let known = options
                    .iter()
                    .any(|arg| arg.get_long() == Some(option) && !arg.is_hide_set());
                assert!(known, "`{}` has no option --{option}: {line}", entry.name);
            }
        }
        let mut args = own_words(&entry.example);
        // The command that `exec`, `mask` and `trace` run.
        if let Some((_, run)) = entry.example.split_once(" -- ") {
            args.push("--");
            args.extend(run.split(' '));
        }
        let parsed = Cli::try_parse_from(args);
        assert!(parsed.is_ok(), "{}: {:?}", entry.example, parsed.err());
    }
}

#[test]
fn the_global_flags_are_the_real_ones() {
    let tree = Cli::command();
    let shown: Vec<String> = page().global_flags.into_iter().map(|it| it.flag).collect();
    let real: Vec<String> = tree
        .get_arguments()
        .filter(|arg| !arg.is_hide_set())
        .map(|arg| match (arg.get_long(), arg.get_short()) {
            (Some(long), _) => format!("--{long}"),
            (None, short) => format!("-{}", short.unwrap_or_default()),
        })
        .collect();
    let names: Vec<&str> = shown
        .iter()
        .filter_map(|flag| flag.split(' ').next())
        .collect();
    assert_eq!(names, real);
}
