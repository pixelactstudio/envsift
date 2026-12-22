//! The questions of `envsift setup`, and saving.
//!
//! Every answer is written to the env file right away, so stopping never loses anything and the
//! file itself is what a later run resumes from. [`Prompter`] is the screen: the terminal in
//! [`super::ask`], a script in the tests.

use std::collections::BTreeMap;

use envsift_core::parser::parse;
use envsift_core::schema::service_word;
use envsift_core::writer::{Unwritable, format_entry};
use zeroize::Zeroizing;

use super::plan::{Entry, Plan, Proposal, Source, State, random_value};
use crate::commands::Context;
use crate::error::CliError;
use crate::share::files::{read_optional, write_private};
use crate::share::{failed, gitignore, live_keys, merge};

/// Title of the variables that belong to no group.
const NO_GROUP: &str = "Other";

/// What to do with the values that need no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyChoice {
    /// Write all of them.
    Write,
    /// Go through them one by one.
    Review,
    /// Write nothing and stop.
    Stop,
}

/// An answer to one question.
pub enum Reply {
    /// Take the suggested value.
    Accept,
    /// Use this value.
    Value(Zeroizing<String>),
    /// Make a random value.
    Generate,
    /// Leave the variable as it is.
    Skip,
    /// Go to the question before this one.
    Back,
    /// Stop asking. Everything answered so far is saved.
    Stop,
}

/// One question.
pub struct Question<'a> {
    /// The variable, with the best value so far as its proposal.
    pub entry: &'a Entry,
    /// 1-based position and number of questions in this round.
    pub position: (usize, usize),
    /// Heading to show when a new group starts.
    pub heading: Option<&'a str>,
}

/// Optional variables that belong together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Heading in the example file, else the first word the names share.
    pub title: String,
    /// Positions in the plan.
    pub entries: Vec<usize>,
}

/// Asks a person.
pub trait Prompter {
    /// What to do with the values that are ready.
    fn ready(&mut self, plan: &Plan, ready: &[usize]) -> Result<ReadyChoice, CliError>;
    /// One value.
    fn question(&mut self, question: &Question<'_>) -> Result<Reply, CliError>;
    /// Which groups of optional variables to go through. Empty when none.
    fn groups(&mut self, plan: &Plan, groups: &[Group]) -> Result<Vec<usize>, CliError>;
}

/// Writes answers and keeps track of them.
pub struct Session<'a> {
    ctx: &'a Context,
    plan: &'a Plan,
    /// Values written in this run, by position in the plan.
    pub filled: BTreeMap<usize, Proposal>,
    /// Values that somebody else wrote to the file during this run, by position in the plan.
    pub found: BTreeMap<usize, Proposal>,
    /// Whether `.gitignore` was changed.
    pub gitignore_updated: bool,
    /// Whether the person stopped before the last question.
    pub stopped: bool,
}

impl<'a> Session<'a> {
    /// Starts without any answers.
    pub fn new(ctx: &'a Context, plan: &'a Plan) -> Self {
        Self {
            ctx,
            plan,
            filled: BTreeMap::new(),
            found: BTreeMap::new(),
            gitignore_updated: false,
            stopped: false,
        }
    }

    /// Writes every value that needs no answer.
    pub fn write_ready(&mut self) -> Result<(), CliError> {
        let plan = self.plan;
        let values = plan
            .positions(Entry::is_ready)
            .into_iter()
            .filter_map(|at| Some((at, plan.entries[at].proposal.clone()?)))
            .collect();
        self.save(values)?;
        Ok(())
    }

    /// Asks what is needed first, then for what only has a stand-in from an earlier run, and then
    /// offers the rest. With `all`, every variable is asked about, also those that have a value
    /// (`--only`).
    pub fn run(&mut self, prompter: &mut dyn Prompter, all: bool) -> Result<(), CliError> {
        let needed = self
            .plan
            .positions(|entry| matches!(entry.state, State::Needed(_)));
        if all {
            let rest = |entry: &Entry| !matches!(entry.state, State::Needed(_));
            let queue: Vec<usize> = needed
                .into_iter()
                .chain(self.plan.positions(rest))
                .collect();
            return self.ask(prompter, &queue);
        }

        let ready = self.plan.positions(Entry::is_ready);
        let mut queue = needed;
        if !ready.is_empty() {
            match prompter.ready(self.plan, &ready)? {
                ReadyChoice::Write => self.write_ready()?,
                ReadyChoice::Review => queue.extend(ready),
                ReadyChoice::Stop => {
                    self.stopped = true;
                    return Ok(());
                }
            }
        }
        let is_old = |entry: &Entry| entry.is_stand_in && !entry.is_ready();
        queue.extend(self.plan.positions(is_old));
        self.ask(prompter, &queue)?;
        let groups = groups(self.plan);
        if self.stopped || groups.is_empty() {
            return Ok(());
        }
        let picked: Vec<usize> = prompter
            .groups(self.plan, &groups)?
            .into_iter()
            .filter_map(|at| groups.get(at))
            .flat_map(|group| group.entries.iter().copied())
            .collect();
        self.ask(prompter, &picked)
    }

    fn ask(&mut self, prompter: &mut dyn Prompter, queue: &[usize]) -> Result<(), CliError> {
        let plan = self.plan;
        let mut next = 0;
        let mut shown_section = None;
        while let Some(&at) = queue.get(next) {
            let planned = &plan.entries[at];
            let entry = Entry {
                item: planned.item.clone(),
                state: if self.found.contains_key(&at) {
                    State::Set(plan.file.clone())
                } else {
                    planned.state.clone()
                },
                // After going back, the last answer is the suggestion.
                proposal: self.latest(at).or(planned.proposal.as_ref()).cloned(),
                is_stand_in: planned.is_stand_in && self.latest(at).is_none(),
            };
            let section = planned.item.section.as_deref();
            let reply = prompter.question(&Question {
                entry: &entry,
                position: (next + 1, queue.len()),
                heading: section.filter(|_| section != shown_section),
            })?;
            shown_section = section;
            let value = match reply {
                Reply::Accept => entry.proposal,
                Reply::Value(value) => Some(typed(value)),
                Reply::Generate => Some(Proposal {
                    value: random_value(&entry.item)
                        .map_err(|error| failed("generate", error.to_string()))?,
                    source: Source::Generated,
                    offer: false,
                }),
                Reply::Skip => None,
                Reply::Back => {
                    next = next.saturating_sub(1);
                    continue;
                }
                Reply::Stop => {
                    self.stopped = true;
                    return Ok(());
                }
            };
            let value = value.filter(|proposal| proposal.source != Source::Current);
            let saved = match value {
                Some(proposal) => self.save(vec![(at, proposal)])?,
                None => true,
            };
            // Otherwise the question comes again, now with the value that was found.
            if saved {
                next += 1;
            }
        }
        Ok(())
    }

    /// What this run last wrote or found in the file for a variable.
    fn latest(&self, at: usize) -> Option<&Proposal> {
        self.found.get(&at).or_else(|| self.filled.get(&at))
    }

    /// Whether nobody has written a value for a variable during this run.
    pub fn is_blank(&self, at: usize) -> bool {
        self.latest(at).is_none()
    }

    /// Writes values to the env file, and returns whether all of them were written. The file is
    /// read again every time, because it may be open in an editor. A value that was not there
    /// when the person was asked stays, and is kept in `found`. Git is told to ignore the file
    /// before the first value goes in.
    fn save(&mut self, mut values: Vec<(usize, Proposal)>) -> Result<bool, CliError> {
        if values.is_empty() {
            return Ok(true);
        }
        self.keep_out_of_git()?;
        let plan = self.plan;
        let target = &plan.target;
        let existing = Zeroizing::new(read_optional(target)?.unwrap_or_default());
        let total = values.len();
        let present = parse(&existing).into_pairs();
        values.retain(|(at, new)| {
            let name = &plan.entries[*at].item.name;
            let Some((_, value)) = present.iter().find(|(key, _)| key == name) else {
                return true;
            };
            let planned = plan.entries[*at].proposal.as_ref();
            let known = self
                .latest(*at)
                .or(planned.filter(|proposal| proposal.source == Source::Current));
            let expected = value.is_empty()
                || *value == new.value
                || known.is_some_and(|known| known.value == *value);
            if !expected {
                self.ctx.output.warn(&format!(
                    "{name} got another value in {} in the meantime, which was kept",
                    plan.file
                ));
                self.filled.remove(at);
                self.found.insert(*at, current(value.clone()));
            }
            expected
        });
        let complete = values.len() == total;
        if values.is_empty() {
            return Ok(complete);
        }
        let incoming: Vec<(String, Zeroizing<String>)> = values
            .iter()
            .map(|(at, proposal)| {
                let name = plan.entries[*at].item.name.clone();
                (name, proposal.value.clone())
            })
            .collect();
        let references: Vec<&str> = values
            .iter()
            .filter(|(_, proposal)| proposal.source == Source::Default)
            .filter(|(_, proposal)| proposal.value.contains("${"))
            .map(|(at, _)| plan.entries[*at].item.name.as_str())
            .collect();
        let merged = merge::apply_with(&existing, &incoming, &|name, value| {
            if references.contains(&name) {
                with_references(name, value)
            } else {
                format_entry(name, value)
            }
        })?;
        write_private(target, merged.as_bytes())?;
        for (at, _) in &values {
            self.found.remove(at);
        }
        self.filled.extend(values);
        Ok(complete)
    }

    /// Makes sure that git ignores the file, when it is inside the project. One that is in git on
    /// purpose stays there.
    pub fn keep_out_of_git(&mut self) -> Result<(), CliError> {
        if self.plan.is_public || gitignore::is_in_git(&self.plan.target) {
            return Ok(());
        }
        self.gitignore_updated |= gitignore::keep_out(&self.plan.repository, &self.plan.target)?;
        Ok(())
    }

    /// Names of written keys that work on live data.
    pub fn live_keys(&self) -> Vec<&str> {
        live_keys(self.filled.iter().map(|(at, proposal)| {
            let name = &self.plan.entries[*at].item.name;
            (name.as_str(), proposal.value.as_str())
        }))
    }
}

fn typed(value: Zeroizing<String>) -> Proposal {
    Proposal {
        value,
        source: Source::Input,
        offer: false,
    }
}

fn current(value: Zeroizing<String>) -> Proposal {
    Proposal {
        value,
        source: Source::Current,
        offer: false,
    }
}

/// `NAME="value"` for an example value with `${OTHER}` in it. In single quotes, which are the
/// default for such text, Docker Compose would not fill the reference in.
fn with_references(name: &str, value: &str) -> Result<Zeroizing<String>, Unwritable> {
    let line = Zeroizing::new(format!("{name}=\"{value}\""));
    let same = matches!(parse(&line).entries.as_slice(), [one] if one.value.as_str() == value);
    if same {
        Ok(line)
    } else {
        format_entry(name, value)
    }
}

/// The optional variables of a plan by heading, in the order of the example file. Without a
/// heading, variables that start with the same word belong together.
pub fn groups(plan: &Plan) -> Vec<Group> {
    let optional = plan.positions(|entry| entry.state == State::Optional);
    let word = |at: usize| service_word(&plan.entries[at].item.name);
    let mut groups: Vec<Group> = Vec::new();
    let mut other = Vec::new();
    for &at in &optional {
        let shared = optional
            .iter()
            .filter(|&&with| word(with) == word(at))
            .count()
            > 1;
        let title = match plan.entries[at].item.section.as_deref() {
            Some(section) => section,
            None if shared => word(at),
            None => {
                other.push(at);
                continue;
            }
        };
        match groups.iter_mut().find(|group| group.title == title) {
            Some(group) => group.entries.push(at),
            None => groups.push(Group {
                title: title.to_owned(),
                entries: vec![at],
            }),
        }
    }
    if !other.is_empty() {
        groups.push(Group {
            title: NO_GROUP.to_owned(),
            entries: other,
        });
    }
    groups
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::*;
    use crate::commands::setup::{SetupArgs, apps, plan};
    use crate::config::Paths;
    use crate::output::Output;

    /// Answers from a list, and what was asked.
    #[derive(Default)]
    struct Script {
        ready: Option<ReadyChoice>,
        replies: VecDeque<Reply>,
        groups: Vec<usize>,
        asked: Vec<String>,
        offered: Vec<String>,
        /// What somebody else writes to a file while the first question is open.
        edit: Option<(PathBuf, &'static str)>,
    }

    impl Script {
        fn edit_file(&mut self) {
            if let Some((path, text)) = self.edit.take() {
                fs::write(path, text).unwrap();
            }
        }
    }

    impl Prompter for Script {
        fn ready(&mut self, _: &Plan, _: &[usize]) -> Result<ReadyChoice, CliError> {
            self.edit_file();
            Ok(self.ready.unwrap_or(ReadyChoice::Write))
        }

        fn question(&mut self, question: &Question<'_>) -> Result<Reply, CliError> {
            self.edit_file();
            let proposal = question.entry.proposal.as_ref();
            let source = proposal.map_or_else(String::new, |found| found.source.label());
            self.asked
                .push(format!("{}:{source}", question.entry.item.name));
            Ok(self.replies.pop_front().unwrap_or(Reply::Stop))
        }

        fn groups(&mut self, _: &Plan, groups: &[Group]) -> Result<Vec<usize>, CliError> {
            self.offered = groups
                .iter()
                .map(|group| format!("{} {}", group.title, group.entries.len()))
                .collect();
            Ok(self.groups.clone())
        }
    }

    fn value(text: &str) -> Reply {
        Reply::Value(Zeroizing::new(text.to_owned()))
    }

    fn project(example: &str) -> (TempDir, Context) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env.example"), example).unwrap();
        let ctx = Context {
            output: Output::plain(),
            paths: Paths {
                config: dir.path().join("config"),
                state: dir.path().join("state"),
            },
            root: dir.path().to_path_buf(),
        };
        (dir, ctx)
    }

    fn run(ctx: &Context, args: &SetupArgs, script: &mut Script) -> bool {
        let picked = apps::pick(ctx, args).unwrap();
        let plan = plan::collect(ctx, args, &picked.jobs[0]).unwrap();
        let mut session = Session::new(ctx, &plan);
        session.run(script, !args.only.is_empty()).unwrap();
        session.stopped
    }

    fn env(root: &Path) -> String {
        fs::read_to_string(root.join(".env")).unwrap_or_default()
    }

    const EXAMPLE: &str = "PORT=3000\nA_TOKEN=\nB_TOKEN=\nC_TOKEN=\n";

    #[test]
    fn saves_after_every_answer_and_resumes() {
        let (dir, ctx) = project(EXAMPLE);
        let mut script = Script {
            replies: VecDeque::from([value("one"), Reply::Stop]),
            ..Script::default()
        };
        assert!(run(&ctx, &SetupArgs::default(), &mut script));
        assert_eq!(script.asked, ["A_TOKEN:", "B_TOKEN:"]);
        assert_eq!(env(dir.path()), "PORT=3000\nA_TOKEN=one\n");

        // The next run goes on where this one stopped.
        let mut script = Script {
            replies: VecDeque::from([Reply::Skip, value("three")]),
            ..Script::default()
        };
        assert!(!run(&ctx, &SetupArgs::default(), &mut script));
        assert_eq!(script.asked, ["B_TOKEN:", "C_TOKEN:"]);
        assert_eq!(env(dir.path()), "PORT=3000\nA_TOKEN=one\nC_TOKEN=three\n");
    }

    #[test]
    fn asks_for_the_few_names_that_the_example_forgot() {
        let (dir, ctx) = project("PORT=3000\n");
        let code = "send(process.env.MAIL_KEY);\n";
        fs::write(dir.path().join("mail.js"), code).unwrap();
        let mut script = Script::default();
        run(&ctx, &SetupArgs::default(), &mut script);
        assert_eq!(script.asked, ["MAIL_KEY:"]);
    }

    #[test]
    fn going_back_changes_the_last_answer() {
        let (dir, ctx) = project(EXAMPLE);
        let mut script = Script {
            replies: VecDeque::from([
                value("wrong"),
                Reply::Back,
                value("right"),
                Reply::Generate,
                Reply::Stop,
            ]),
            ..Script::default()
        };
        run(&ctx, &SetupArgs::default(), &mut script);
        let asked = [
            "A_TOKEN:",
            "B_TOKEN:",
            "A_TOKEN:input",
            "B_TOKEN:",
            "C_TOKEN:",
        ];
        assert_eq!(script.asked, asked);
        let env = env(dir.path());
        assert!(
            env.starts_with("PORT=3000\nA_TOKEN=right\nB_TOKEN="),
            "{env}"
        );
        assert_eq!(env.lines().last().unwrap().len(), "B_TOKEN=".len() + 64);
    }

    #[test]
    fn reviews_or_stops_before_writing_what_is_ready() {
        let (dir, ctx) = project(EXAMPLE);
        let mut script = Script {
            ready: Some(ReadyChoice::Stop),
            ..Script::default()
        };
        assert!(run(&ctx, &SetupArgs::default(), &mut script));
        assert_eq!(env(dir.path()), "");

        let mut script = Script {
            ready: Some(ReadyChoice::Review),
            replies: VecDeque::from([Reply::Skip, Reply::Skip, Reply::Skip, Reply::Accept]),
            ..Script::default()
        };
        run(&ctx, &SetupArgs::default(), &mut script);
        assert_eq!(script.asked.last().unwrap(), "PORT:default");
        assert_eq!(env(dir.path()), "PORT=3000\n");
    }

    #[test]
    fn large_files_offer_optional_variables_by_group() {
        let mut example =
            String::from("# Required.\nMAIN_TOKEN=\n\n# Stripe\nSTRIPE_A=\nSTRIPE_B=\n\n");
        for number in 0..12 {
            writeln!(example, "X{number}_FLAG=\n").unwrap();
        }
        example.push_str("MAIL_HOST_A=\n\nMAIL_HOST_B=\n");
        let (dir, ctx) = project(&example);
        let mut script = Script {
            replies: VecDeque::from([value("main"), value("a"), Reply::Skip]),
            groups: vec![0],
            ..Script::default()
        };
        assert!(!run(&ctx, &SetupArgs::default(), &mut script));
        assert_eq!(script.asked, ["MAIN_TOKEN:", "STRIPE_A:", "STRIPE_B:"]);
        assert_eq!(script.offered, ["Stripe 2", "MAIL 2", "Other 12"]);
        assert_eq!(env(dir.path()), "MAIN_TOKEN=main\nSTRIPE_A=a\n");
    }

    #[test]
    fn only_asks_again_about_values_that_are_set() {
        let (dir, ctx) = project(EXAMPLE);
        fs::write(dir.path().join(".env"), "A_TOKEN=old\nB_TOKEN=keep\n").unwrap();
        let args = SetupArgs {
            only: vec!["*_TOKEN".into()],
            ..SetupArgs::default()
        };
        let mut script = Script {
            replies: VecDeque::from([Reply::Skip, value("new"), Reply::Accept]),
            ..Script::default()
        };
        run(&ctx, &args, &mut script);
        assert_eq!(
            script.asked,
            ["C_TOKEN:", "A_TOKEN:current", "B_TOKEN:current"]
        );
        assert_eq!(env(dir.path()), "A_TOKEN=new\nB_TOKEN=keep\n");
    }

    #[test]
    fn asks_later_for_what_only_has_a_stand_in() {
        let (dir, ctx) = project("PORT=3000\nRESEND_API_KEY=resend-api-key\nA_TOKEN=\n");
        let mut script = Script {
            replies: VecDeque::from([value("a")]),
            ..Script::default()
        };
        run(&ctx, &SetupArgs::default(), &mut script);
        assert_eq!(script.asked, ["A_TOKEN:"]);
        let first = "PORT=3000\nRESEND_API_KEY=resend-api-key\nA_TOKEN=a\n";
        assert_eq!(env(dir.path()), first);

        // Enter keeps it, so the next run asks again.
        for (reply, written) in [(Reply::Accept, "resend-api-key"), (value("mine"), "mine")] {
            let mut script = Script {
                replies: VecDeque::from([reply]),
                ..Script::default()
            };
            assert!(!run(&ctx, &SetupArgs::default(), &mut script));
            assert_eq!(script.asked, ["RESEND_API_KEY:current"]);
            assert_eq!(env(dir.path()), first.replace("resend-api-key", written));
        }
        let mut script = Script::default();
        assert!(!run(&ctx, &SetupArgs::default(), &mut script));
        assert_eq!(script.asked, [] as [String; 0]);
    }

    #[test]
    fn keeps_what_somebody_else_wrote_in_the_meantime() {
        let example = "A_TOKEN=\nB_TOKEN=\n";
        let (dir, ctx) = project(example);
        let mut script = Script {
            replies: VecDeque::from([value("mine"), Reply::Accept, value("b")]),
            edit: Some((dir.path().join(".env"), "A_TOKEN=theirs\n")),
            ..Script::default()
        };
        assert!(!run(&ctx, &SetupArgs::default(), &mut script));
        assert_eq!(script.asked, ["A_TOKEN:", "A_TOKEN:current", "B_TOKEN:"]);
        assert_eq!(env(dir.path()), "A_TOKEN=theirs\nB_TOKEN=b\n");

        // Whoever has seen that value may replace it.
        let (dir, ctx) = project(example);
        let mut script = Script {
            replies: VecDeque::from([value("mine"), value("mine"), Reply::Stop]),
            edit: Some((dir.path().join(".env"), "A_TOKEN=theirs\n")),
            ..Script::default()
        };
        run(&ctx, &SetupArgs::default(), &mut script);
        assert_eq!(script.asked, ["A_TOKEN:", "A_TOKEN:current", "B_TOKEN:"]);
        assert_eq!(env(dir.path()), "A_TOKEN=mine\n");

        // The same for values that are written without a question.
        let (dir, ctx) = project(EXAMPLE);
        let mut script = Script {
            edit: Some((dir.path().join(".env"), "PORT=4000\n")),
            ..Script::default()
        };
        run(&ctx, &SetupArgs::default(), &mut script);
        assert_eq!(env(dir.path()), "PORT=4000\n");
    }

    #[test]
    fn references_stay_references() {
        let (dir, ctx) = project("DB_USER=app\nDB_URL=postgres://${DB_USER}@localhost/app\n");
        run(&ctx, &SetupArgs::default(), &mut Script::default());
        assert_eq!(
            env(dir.path()),
            "DB_USER=app\nDB_URL=\"postgres://${DB_USER}@localhost/app\"\n"
        );
    }
}
