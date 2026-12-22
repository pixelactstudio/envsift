//! The terminal app: `envsift` without a command, or `envsift ui`.
//!
//! - [`app`] is the state: what keys, clicks and messages do. It has no side effects, so tests
//!   drive it without a terminal.
//! - [`screens`] and [`overlay`] draw with [`look`], in the same colors as the commands.
//! - [`project`] is what the screens know about the repository: names and places, no values.
//! - [`terminal`] takes over the terminal and gives it back in every case.
//! - This file is the loop between them. Everything that can take time runs in a thread and
//!   reports back with a [`Msg`], so a key never waits.
//!
//! Only a person can start the app, see [`Person`]. Values are read from their file when somebody
//! asks to see one, and hidden after some seconds, when the selection moves, and when the
//! terminal loses the keyboard.

mod app;
mod fuzzy;
mod input;
mod look;
mod overlay;
mod project;
mod screens;
mod terminal;
mod work;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use envsift_core::envfiles::is_env_file_name;
use ratatui_crossterm::crossterm::event;

pub use self::terminal::is_usable;

use self::app::{App, Effect, Msg};
use self::look::Look;
use self::screens::agents::News;
use self::terminal::{Screen, Stop};
use self::work::Work;
use crate::broker::approvals::{Approvals, Event};
use crate::broker::caller::Person;
use crate::commands::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::ui::{Theme, Tone};

/// How long to wait for a key before looking for messages.
const WAIT: Duration = Duration::from_millis(80);

/// Times such as `3 min ago` are drawn again after this long.
const REDRAW: Duration = Duration::from_secs(15);

/// How often env files are checked for changes.
const WATCH: Duration = Duration::from_secs(1);

/// Runs the app until the person quits.
pub fn run(ctx: &Context) -> CommandResult {
    if ctx.output.is_json() || !is_usable() {
        return Err(CliError::Usage("the terminal app needs a terminal".into())
            .why("it reads keys and draws on the screen")
            .next_step("use a command with `--json`, such as `envsift scan --json`"));
    }
    let person = Arc::new(Person::at_terminal()?);
    let stop = Stop::listen();
    let mut screen = Screen::open()?;
    let name = name_of(&ctx.root);
    let look = Look::new(Theme::stdout()).for_locale(&process_env);
    let mut app = App::new(look, name, Instant::now());
    // Before the reader takes every processor.
    screen.draw(|frame| app.draw(frame))?;
    let (sender, inbox) = mpsc::channel();
    let reader = start_reader(ctx.root.clone(), sender.clone());
    let work = Work::new(ctx, person, sender.clone(), stop.ended());
    watch_agents(ctx, sender);
    let mut session = Session {
        app,
        inbox,
        reader,
        work,
        stop,
    };
    let ended = session.run(&mut screen);
    // The terminal first: a traced command can take a moment to stop.
    drop(screen);
    drop(session);
    ended?;
    Ok(ExitStatus::Success)
}

/// The name of the project for the corner: its folder.
fn name_of(root: &Path) -> String {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // The repository, when envsift was started in a folder of it.
    let repository = root.ancestors().find(|folder| folder.join(".git").exists());
    let folder = repository.unwrap_or(&root).file_name();
    folder
        .unwrap_or(root.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// One run of the app.
struct Session {
    app: App,
    inbox: Receiver<Msg>,
    /// Asks for the repository to be read again.
    reader: Sender<()>,
    work: Work,
    stop: Stop,
}

impl Session {
    fn run(&mut self, screen: &mut Screen) -> Result<(), CliError> {
        let mut is_stale = false;
        let mut drawn = Instant::now();
        let mut title = String::new();
        loop {
            if is_stale || drawn.elapsed() >= REDRAW {
                screen.draw(|frame| self.app.draw(frame))?;
                drawn = Instant::now();
            }
            is_stale = false;
            if self.stop.is_requested() {
                return Ok(());
            }
            let mut wait = WAIT;
            // Everything that was typed by now, so that a burst of keys is drawn once.
            while event::poll(wait).map_err(broken)? {
                wait = Duration::ZERO;
                is_stale = true;
                let event = event::read().map_err(broken)?;
                let effect = self.app.handle(event, Instant::now());
                if self.carry_out(effect, screen)? {
                    return Ok(());
                }
            }
            let mut asked = false;
            while let Ok(msg) = self.inbox.try_recv() {
                is_stale = true;
                if let Msg::News(News::Event(event)) = &msg {
                    asked |= matches!(**event, Event::Asked(_));
                }
                match &msg {
                    Msg::Project(project) => self.work.found(&project.root),
                    Msg::Read(Err(_)) => self.work.found_none(),
                    _ => {}
                }
                let effect = self.app.receive(msg, Instant::now());
                if self.carry_out(effect, screen)? {
                    return Ok(());
                }
            }
            is_stale |= self.app.tick(Instant::now()) || self.app.is_moving();
            if self.app.title() != title || asked {
                title = self.app.title();
                screen.call(&title, asked);
            }
        }
    }

    /// Does what the app cannot do itself. Returns whether to quit.
    fn carry_out(&mut self, effect: Option<Effect>, screen: &mut Screen) -> Result<bool, CliError> {
        match effect {
            None => {}
            Some(Effect::Quit) => return Ok(true),
            Some(Effect::Refresh) => {
                self.work.look_at_agents();
                // Without a reader there is nothing to refresh; its error was shown.
                let _asked = self.reader.send(());
            }
            Some(Effect::Copy(text)) => {
                screen.copy(&text)?;
                self.app.say(Tone::Good, &format!("Copied `{text}`"));
            }
            Some(Effect::Edit { file, line }) => {
                self.app.hide();
                let path = self.work.path(&file);
                let opened = screen.lend(|| work::open_editor(&path, line))?;
                self.stop.forget();
                if let Err(error) = opened {
                    self.app.receive(Msg::Done(Err(error)), Instant::now());
                }
            }
            Some(Effect::Run { words, folder }) => {
                self.app.hide();
                let ran = screen.lend(|| self.work.run_command(&words, &folder))?;
                self.stop.forget();
                if let Err(error) = ran {
                    self.app.receive(Msg::Done(Err(error)), Instant::now());
                }
                self.work.look_at_agents();
            }
            Some(Effect::Suspend) => {
                self.app.hide();
                #[cfg(unix)]
                screen.lend(terminal::suspend)?;
            }
            Some(effect) => self.work.start(effect),
        }
        Ok(false)
    }
}

fn broken(error: std::io::Error) -> CliError {
    CliError::io("could not read the keyboard", error)
}

/// Turns a panic of `work` in the background into an error. The panic hook keeps its message.
fn caught<T>(what: &str, work: impl FnOnce() -> Result<T, CliError>) -> Result<T, CliError> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
        Err(CliError::failed("internal", format!("could not {what}"))
            .next_step("quit to see what went wrong"))
    })
}

/// Reads the repository in the background: now, when asked, and when an env file changes.
fn start_reader(start: PathBuf, sender: Sender<Msg>) -> Sender<()> {
    let (ask, asked) = mpsc::channel();
    thread::spawn(move || {
        loop {
            let folders = RefCell::new(BTreeSet::new());
            let before = RefCell::new(Vec::new());
            let report = |project: project::Project| {
                if folders.borrow().is_empty() {
                    folders.replace(project.folders.clone());
                    before.replace(stamps(&project.folders));
                    let _sent = sender.send(Msg::Branch(project::branch(&project.root)));
                }
                sender.send(Msg::Project(Arc::new(project))).is_ok()
            };
            if sender.send(Msg::Reading).is_err() {
                return;
            }
            let result = caught("read this project", || project::read(&start, &report));
            if sender.send(Msg::Read(result)).is_err() {
                return;
            }
            loop {
                match asked.recv_timeout(WATCH) {
                    Ok(()) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        if stamps(&folders.borrow()) != *before.borrow() {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            // One reading answers every request so far.
            while asked.try_recv().is_ok() {}
        }
    });
    ask
}

/// What says that an env file changed: its size and time.
type Stamp = (PathBuf, Option<SystemTime>, u64);

/// The env files in these folders as they are now.
fn stamps(folders: &BTreeSet<PathBuf>) -> Vec<Stamp> {
    let files = folders
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok());
    let files = files.flatten().filter_map(Result::ok);
    let files = files.filter(|file| {
        let name = file.file_name();
        let name = name.to_string_lossy();
        is_env_file_name(&name) || name == "turbo.json" || name == "turbo.jsonc"
    });
    let mut stamps: Vec<Stamp> = files
        .filter_map(|file| {
            // Follows a link, whose file may change.
            let data = fs::metadata(file.path()).ok()?;
            Some((file.path(), data.modified().ok(), data.len()))
        })
        .collect();
    stamps.sort();
    stamps
}

/// Passes on what happens in the queue and the log of the agents.
fn watch_agents(ctx: &Context, sender: Sender<Msg>) {
    let queue = Approvals::new(&ctx.paths.state);
    thread::spawn(move || {
        let subscription = queue.subscribe();
        let log = match queue.activity(screens::agents::ENTRIES) {
            Ok(entries) => Msg::News(News::Log(entries)),
            Err(error) => Msg::Done(Err(error)),
        };
        if sender.send(log).is_err() {
            return;
        }
        for event in &subscription.events {
            let news = News::Event(Box::new(event));
            if sender.send(Msg::News(news)).is_err() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod app_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_changed_env_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let folders = BTreeSet::from([dir.path().to_path_buf()]);
        let empty = stamps(&folders);
        assert_eq!(empty, [] as [Stamp; 0]);
        fs::write(dir.path().join("next-env.d.ts"), "").unwrap();
        assert_eq!(stamps(&folders), empty);
        fs::write(dir.path().join(".env.local"), "A=1\n").unwrap();
        let one = stamps(&folders);
        assert_ne!(one, empty);
        fs::write(dir.path().join(".env.local"), "A=12\n").unwrap();
        assert_ne!(stamps(&folders), one);
    }

    #[test]
    fn the_reader_reads_again_when_asked_and_when_files_change() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=1\n").unwrap();
        let (sender, inbox) = mpsc::channel();
        let ask = start_reader(dir.path().to_path_buf(), sender);
        let next = || {
            let mut names = Vec::new();
            loop {
                match inbox.recv_timeout(Duration::from_secs(30)).unwrap() {
                    Msg::Project(project) => {
                        let variables = project.variables.iter();
                        names = variables.map(|it| it.name.clone()).collect();
                    }
                    Msg::Read(result) => {
                        result.unwrap();
                        return names;
                    }
                    _ => {}
                }
            }
        };
        assert_eq!(next(), ["A"]);
        fs::write(dir.path().join(".env"), "A=1\nB=2\n").unwrap();
        assert_eq!(next(), ["A", "B"]);
        ask.send(()).unwrap();
        assert_eq!(next(), ["A", "B"]);
    }

    #[test]
    fn names_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("shop").join("apps").join("web");
        fs::create_dir_all(&app).unwrap();
        assert_eq!(name_of(&app), "web");
        fs::create_dir(dir.path().join("shop").join(".git")).unwrap();
        assert_eq!(name_of(&app), "shop");
    }
}
