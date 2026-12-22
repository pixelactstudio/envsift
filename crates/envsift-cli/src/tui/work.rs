//! What the app does outside of itself: reads and writes env files, answers agents, traces
//! commands, looks for leaks, and starts editors, browsers and envsift commands.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anstream::adapter::StripBytes;
use envsift_core::envfiles::in_git_repo;
use envsift_core::parser::parse;
use envsift_core::schema;
use envsift_core::time::now_unix;
use envsift_core::trace::Access;
use zeroize::Zeroizing;

use super::app::{Effect, Msg};
use super::caught;
use super::screens::agents::News;
use super::screens::variables::Revealed;
use super::screens::{leaks, trace};
use crate::broker::agreed::Agreed;
use crate::broker::approvals::{Approvals, Decision, Request};
use crate::broker::caller::Person;
use crate::broker::grants::Grants;
use crate::broker::{pause, project_base, status};
use crate::commands::Context;
use crate::commands::exposed::{new_fingerprinter, scan_options};
use crate::commands::fix;
use crate::commands::report::browser;
use crate::commands::setup::random_value;
use crate::commands::trace::live::{Live, Update};
use crate::commands::trace::{DEFAULT_ALLOW_FILE, TraceArgs, accept};
use crate::config::process_env;
use crate::error::CliError;
use crate::ops::exposed::{self, Exposed};
use crate::share::files::{is_in_project, read_optional, write_private};
use crate::share::{gitignore, merge};

/// How often a traced command is asked for news.
const FOLLOW: Duration = Duration::from_millis(60);

/// Most updates of a traced command at once, so that one that never stops writing cannot keep the
/// screen from changing.
const UPDATES: usize = 1000;

/// Longest line of a traced command in bytes.
const LONGEST: usize = 64 * 1024;

/// What an effect says when it worked, and whether files changed.
type Report = Result<(String, bool), CliError>;

/// Carries out effects in the background.
pub struct Work {
    /// The repository that paths are relative to. Empty until it was found.
    root: PathBuf,
    /// Effects that were asked for before that.
    waiting: Vec<Effect>,
    /// Settings for commands that run behind the screen.
    ctx: Context,
    person: Arc<Person>,
    sender: Sender<Msg>,
    /// Asks for another look at what keeps the agents of a project from its values.
    look: Sender<Context>,
    /// Is set when the app has to end at once.
    ended: Arc<AtomicBool>,
    tracing: Option<Tracing>,
}

impl Work {
    pub fn new(
        ctx: &Context,
        person: Arc<Person>,
        sender: Sender<Msg>,
        ended: Arc<AtomicBool>,
    ) -> Self {
        Self {
            root: PathBuf::new(),
            waiting: Vec::new(),
            ctx: Context {
                output: ctx.output.silent(),
                ..ctx.clone()
            },
            person,
            look: start_looking(sender.clone()),
            sender,
            ended,
            tracing: None,
        }
    }

    /// Notes where the repository is. The first time it also looks at how agents are set up.
    pub fn found(&mut self, root: &Path) {
        if self.root != root {
            self.root = root.to_path_buf();
            self.look_at_agents();
            for effect in std::mem::take(&mut self.waiting) {
                self.start(effect);
            }
        }
    }

    /// There is no repository to find. Then everything is about the folder that the app was
    /// started in.
    pub fn found_none(&mut self) {
        if !self.has_root() {
            let start = self.ctx.root.clone();
            self.found(&start);
        }
    }

    fn has_root(&self) -> bool {
        !self.root.as_os_str().is_empty()
    }

    /// The path of a file or a folder of the repository.
    pub fn path(&self, file: &str) -> PathBuf {
        let is_known = self.has_root();
        let root = if is_known { &self.root } else { &self.ctx.root };
        root.join(file)
    }

    /// Runs `job` in the background and sends what it returns.
    fn send(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let sender = self.sender.clone();
        thread::spawn(move || {
            // When the app is gone, nobody wants the answer.
            let _sent = sender.send(job());
        });
    }

    /// Starts an effect. The ones that need the terminal are not for this function.
    pub fn start(&mut self, effect: Effect) {
        // Without the root they would be about the wrong folder or the wrong project.
        let needs_root = !matches!(
            effect,
            Effect::Answer { .. }
                | Effect::Browse(_)
                | Effect::Pause
                | Effect::Resume
                | Effect::LookAtAgents
        );
        if needs_root && !self.has_root() {
            self.waiting.push(effect);
            return;
        }
        let root = self.root.clone();
        match effect {
            Effect::Reveal { file, name } => self.send(move || {
                read_value(&root, &file, &name)
                    .map_or_else(failed, |value| Msg::Revealed(Revealed { name, value }))
            }),
            Effect::Load { file, name } => self.send(move || {
                read_value(&root, &file, &name)
                    .map_or_else(failed, |value| Msg::Loaded { name, value })
            }),
            Effect::Propose { name, example } => self.send(move || {
                propose(&root, &name, example.as_deref())
                    .map_or_else(failed, |value| Msg::Proposed { name, value })
            }),
            Effect::Save { file, name, value } => {
                self.send(move || Msg::Done(save(&root, &file, name, value.0)));
            }
            Effect::Change(change) => self.send(move || {
                let done = fix::apply(&root, &change);
                Msg::Done(done.map(|()| (format!("Done: {}", change.title), true)))
            }),
            Effect::Browse(url) => self.send(move || Msg::Done(browse(&url))),
            Effect::Answer { request, decision } => {
                let (person, state) = (Arc::clone(&self.person), self.ctx.paths.state.clone());
                self.change_agents(move || {
                    answer(&Approvals::new(&state), &person, &request, decision)
                });
            }
            Effect::Revoke => {
                let state = self.ctx.paths.state.clone();
                self.change_agents(move || revoke(&state, &root));
            }
            Effect::Pause | Effect::Resume => {
                let (person, state) = (Arc::clone(&self.person), self.ctx.paths.state.clone());
                self.change_agents(move || {
                    let text = if effect == Effect::Pause {
                        pause::pause(&person, &state)?;
                        "Agents are paused, in every project. They get no values."
                    } else {
                        pause::resume(&person, &state)?;
                        "Agents can work again."
                    };
                    Ok((text.to_owned(), false))
                });
            }
            Effect::LookAtAgents => self.look_at_agents(),
            Effect::Trace { command, folder } => self.trace(&command, &folder),
            Effect::StopTrace => {
                if let Some(tracing) = &self.tracing {
                    tracing.stop.store(true, Ordering::SeqCst);
                }
            }
            Effect::Allow { accesses, folder } => self.send(move || {
                allow(&root, &folder, &accesses)
                    .map_or_else(failed, |()| Msg::Trace(trace::News::Allowed))
            }),
            Effect::FindLeaks => {
                let sender = self.sender.clone();
                self.send(move || {
                    let tell = |percent| {
                        let _sent = sender.send(Msg::Leaks(leaks::News::Progress(percent)));
                    };
                    let found = caught("look for secrets", || find_leaks(&root, &tell));
                    Msg::Leaks(leaks::News::Found(found.map(Box::new)))
                });
            }
            Effect::Quit
            | Effect::Refresh
            | Effect::Edit { .. }
            | Effect::Copy(_)
            | Effect::Run { .. }
            | Effect::Suspend => {}
        }
    }

    /// Runs a command in a folder of the repository under the hooks of `envsift trace`.
    fn trace(&mut self, command: &str, folder: &str) {
        let ctx = Context {
            root: self.path(folder),
            ..self.ctx.clone()
        };
        let mut args = TraceArgs::of(words(command));
        // Not in the repository, and not the file of another app.
        let name = format!("app-trace-{}.jsonl", std::process::id());
        args.out = ctx.paths.state.join(name);
        // The one before is over, but it may still remove its file.
        self.tracing = None;
        let mut tracing = Tracing::default();
        let (stop, left) = (Arc::clone(&tracing.stop), Arc::clone(&tracing.left));
        let ended = Arc::clone(&self.ended);
        let sender = self.sender.clone();
        tracing.thread = Some(thread::spawn(move || {
            let is_over = || left.load(Ordering::SeqCst) || ended.load(Ordering::SeqCst);
            let tell = |news| {
                let _sent = sender.send(Msg::Trace(news));
            };
            let work = || follow(&ctx, &args, &stop, &is_over, &tell);
            if let Err(error) = caught("trace this command", work) {
                tell(trace::News::Ended(Err(error)));
            }
            let _removed = fs::remove_file(&args.out);
        }));
        self.tracing = Some(tracing);
    }

    /// The settings to look at the agents with, once the repository is known: in the folder that
    /// the app was started in, as `envsift agent status` does there.
    fn here(&self) -> Option<Context> {
        let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.has_root().then(|| {
            let start = &self.ctx.root;
            let is_inside = real(start).starts_with(real(&self.root));
            Context {
                root: if is_inside { start } else { &self.root }.clone(),
                ..self.ctx.clone()
            }
        })
    }

    /// Changes what agents may do, then looks at it again.
    fn change_agents(&self, change: impl FnOnce() -> Report + Send + 'static) {
        let (here, look, sender) = (self.here(), self.look.clone(), self.sender.clone());
        thread::spawn(move || {
            let _sent = sender.send(Msg::Done(change()));
            if let Some(ctx) = here {
                let _asked = look.send(ctx);
            }
        });
    }

    /// Reads what keeps the agents of the project from its values, and what they may use now.
    pub fn look_at_agents(&self) {
        if let Some(ctx) = self.here() {
            let _asked = self.look.send(ctx);
        }
    }

    /// Runs an envsift command in a folder of the repository and waits for Enter, so that its
    /// output can be read.
    pub fn run_command(&self, words: &[String], folder: &str) -> Result<(), CliError> {
        let program = std::env::current_exe()
            .map_err(|error| CliError::io("could not find envsift", error))?;
        let mut line = String::from("envsift");
        for word in words {
            let _ = write!(line, " {word}");
        }
        print_line(&format!("$ {line}\n"));
        Command::new(program)
            .arg("-C")
            .arg(self.path(folder))
            .args(words)
            .status()
            .map_err(|error| CliError::io(format!("could not run `{line}`"), error))?;
        // The command said itself how it went.
        print_line("\nPress Enter to go back.");
        let _line = io::stdin().lock().read_line(&mut String::new());
        Ok(())
    }
}

/// A traced command and the thread that follows it. Dropping it stops the command and waits for
/// that, two seconds at most.
#[derive(Default)]
struct Tracing {
    /// Ctrl-C for the command.
    stop: Arc<AtomicBool>,
    /// Nobody wants to know more about it.
    left: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Tracing {
    fn drop(&mut self) {
        self.left.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            // A panic was reported already.
            let _ended = thread.join();
        }
    }
}

/// The words of a typed command. A plain line runs as it is, so that the trace knows the program.
/// Everything else is for the shell.
fn words(command: &str) -> Vec<String> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || " -_./:@,+=".contains(c);
    let words: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    let sets_variable = words.first().is_some_and(|word| word.contains('='));
    if command.chars().all(is_plain) && !sets_variable {
        return words;
    }
    let shell = if cfg!(windows) {
        ["cmd", "/C", command]
    } else {
        ["sh", "-c", command]
    };
    shell.map(str::to_owned).to_vec()
}

/// Runs a traced command and tells what it does until it ends or `is_over`.
fn follow(
    ctx: &Context,
    args: &TraceArgs,
    stop: &AtomicBool,
    is_over: &dyn Fn() -> bool,
    tell: &dyn Fn(trace::News),
) -> Result<(), CliError> {
    fs::create_dir_all(&ctx.paths.state)
        .map_err(|error| CliError::io("could not create the state folder", error))?;
    // Dropping it ends the command.
    let mut live = Live::start(ctx, args)?;
    let mut lines = Lines::default();
    while !is_over() {
        if stop.swap(false, Ordering::SeqCst) {
            live.stop();
        }
        let mut output = Vec::new();
        let mut has_events = false;
        for update in std::iter::from_fn(|| live.try_next()).take(UPDATES) {
            match update {
                Update::Output(bytes) => output.extend(lines.add(&bytes)),
                Update::Events(_) => has_events = true,
                Update::Done(result) => {
                    let result = *result;
                    output.extend(lines.add(b"\n").into_iter().filter(|it| !it.is_empty()));
                    tell(trace::News::Output(output));
                    tell(trace::News::Ended(result.map(Box::new)));
                    return Ok(());
                }
            }
        }
        if !output.is_empty() {
            tell(trace::News::Output(output));
        }
        if has_events {
            tell(trace::News::Data(Box::new(live.data())));
        }
        thread::sleep(FOLLOW);
    }
    Ok(())
}

/// Makes lines of the raw output of a program, without escape codes.
#[derive(Default)]
struct Lines {
    strip: StripBytes,
    /// A line that has no end yet.
    open: Vec<u8>,
}

impl Lines {
    /// The lines that `bytes` complete.
    fn add(&mut self, bytes: &[u8]) -> Vec<String> {
        for part in self.strip.strip_next(bytes) {
            self.open.extend_from_slice(part);
        }
        let end = self.open.iter().rposition(|byte| *byte == b'\n');
        let is_long = self.open.len() > LONGEST;
        let Some(end) = end.or(is_long.then(|| self.open.len() - 1)) else {
            return Vec::new();
        };
        let rest = self.open.split_off(end + 1);
        let whole = std::mem::replace(&mut self.open, rest);
        let text = String::from_utf8_lossy(&whole);
        let lines = text.lines().map(|line| {
            // A program writes over a line to show progress.
            let shown = line.trim_end_matches('\r').rsplit('\r').next();
            shown.unwrap_or_default().to_owned()
        });
        lines.collect()
    }
}

/// Looks for secrets on this machine. `tell` gets the percentage while files of AI tools are read.
fn find_leaks(root: &Path, tell: &dyn Fn(u8)) -> Result<Exposed, CliError> {
    let options = scan_options(root, &[], None, true)?;
    let fingerprinter = new_fingerprinter()?;
    let mut last = None;
    let mut progress = |done: u64, total: u64| {
        let percent = done.saturating_mul(100).checked_div(total);
        let percent = percent.and_then(|percent| u8::try_from(percent).ok());
        if let Some(percent) = percent.filter(|_| percent != last) {
            last = Some(percent);
            tell(percent);
        }
    };
    Ok(exposed::scan_with(&options, &fingerprinter, &mut progress))
}

/// Prints outside of the app. Nothing depends on it.
fn print_line(text: &str) {
    let _written = writeln!(io::stdout(), "{}", crate::ui::escape(text));
}

fn failed(error: CliError) -> Msg {
    Msg::Done(Err(error))
}

/// Reads one value. The app does not keep values, so this is the only way to one.
fn read_value(root: &Path, file: &str, name: &str) -> Result<Zeroizing<String>, CliError> {
    let text = Zeroizing::new(read_optional(&root.join(file))?.unwrap_or_default());
    let document = parse(&text);
    let entry = document.get(name);
    entry
        .map(|entry| entry.value.clone())
        .ok_or_else(|| CliError::failed("gone", format!("`{name}` is not in {file} any more")))
}

/// A random value that fits the variable, as its template describes it.
fn propose(root: &Path, name: &str, example: Option<&str>) -> Result<Zeroizing<String>, CliError> {
    let text = match example {
        Some(file) => read_optional(&root.join(file))?.unwrap_or_default(),
        None => String::new(),
    };
    let described = schema::parse(&text);
    let blank = schema::parse(&format!("{name}=\n"));
    let item = described.get(name).or_else(|| blank.get(name));
    let item =
        item.ok_or_else(|| CliError::Usage(format!("`{name}` cannot be written to an env file")))?;
    random_value(item).map_err(|error| CliError::failed("generate", error.to_string()))
}

/// Refuses to write through a link that leads out of the repository: whoever made the repository
/// chose where it leads. `envsift setup` can ask about it, a box in the app cannot show enough.
fn check_link(root: &Path, file: &Path) -> Result<(), CliError> {
    if is_in_project(root, &root.join(file)) {
        return Ok(());
    }
    let file = file.display();
    Err(
        CliError::failed("outside", format!("{file} leads out of this project"))
            .why("nothing was written, edit it yourself"),
    )
}

/// Adds what packages did in a folder to its allow file.
fn allow(root: &Path, folder: &str, accesses: &[Access]) -> Result<(), CliError> {
    let file = Path::new(folder).join(DEFAULT_ALLOW_FILE);
    // The check can only follow a folder that exists. This does not go through a link.
    if let Some(folder) = root.join(&file).parent() {
        fs::create_dir_all(folder)
            .map_err(|error| CliError::io("could not create a folder for the allow file", error))?;
    }
    check_link(root, &file)?;
    accept(&root.join(folder), accesses)?;
    Ok(())
}

/// Writes one value. The rest of the file stays as it is, and git does not get a new file.
fn save(root: &Path, file: &str, name: String, value: Zeroizing<String>) -> Report {
    check_link(root, Path::new(file))?;
    let path = root.join(file);
    let old = Zeroizing::new(read_optional(&path)?.unwrap_or_default());
    let done = format!("Saved `{name}` in {file}");
    let text = merge::apply(&old, &[(name, value)])?;
    if in_git_repo(root) && !gitignore::is_tracked(root, file) {
        gitignore::ensure_ignored(root, file)?;
    }
    write_private(&path, text.as_bytes())?;
    Ok((done, true))
}

/// Opens a web page, or says its address when there is no browser here.
fn browse(url: &str) -> Report {
    // Windows opens it through a shell, and other schemes can start programs.
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-._~:/?#=+".contains(c);
    if !url.starts_with("https://") || !url.chars().all(is_plain) {
        let error = format!("`{url}` is not a web page to open");
        return Err(CliError::failed("address", error));
    }
    // Over SSH a browser would open on the other machine, if at all.
    let is_remote = process_env("SSH_CONNECTION").is_some_and(|it| !it.is_empty());
    let opened = !is_remote && browser(url).status().is_ok_and(|it| it.success());
    let verb = if opened { "Opened" } else { "Open" };
    Ok((format!("{verb} {url}"), false))
}

/// Looks at the agents of a project in the background each time it is asked.
fn start_looking(sender: Sender<Msg>) -> Sender<Context> {
    let (ask, asked) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(ctx) = asked.recv() {
            // One look answers every request so far: an agent can run many commands in a row.
            let ctx = asked.try_iter().last().unwrap_or(ctx);
            look_at_agents(&ctx, &sender);
        }
    });
    ask
}

fn look_at_agents(ctx: &Context, sender: &Sender<Msg>) {
    let grants = Grants::for_project(&ctx.paths.state, &ctx.root).list(now_unix());
    let _sent = sender.send(Msg::News(News::Grants(grants)));
    let status = caught("look at the agents", || status::collect(ctx));
    let status = status.map(|status| Msg::News(News::Status(Box::new(status))));
    let _sent = sender.send(status.unwrap_or_else(failed));
}

/// Takes back everything that a person allowed the agents of a project, like
/// `envsift agent revoke`.
fn revoke(state: &Path, root: &Path) -> Report {
    let project = project_base(root).to_string_lossy().into_owned();
    let mut allowed = Grants::for_base(state, &project).revoke(None)?;
    let hosts = Agreed::for_base(state, &project).forget()?;
    allowed.extend(hosts.iter().map(|host| host.target().to_owned()));
    let text = if allowed.is_empty() {
        "Nothing was allowed".to_owned()
    } else {
        format!("Agents have to ask again for {}", allowed.join(", "))
    };
    Ok((text, false))
}

fn answer(queue: &Approvals, person: &Person, shown: &Request, decision: Decision) -> Report {
    let request = queue.answer(person, shown, decision)?;
    let text = match decision {
        Decision::Once if request.question.is_about_hosts() => "Allowed from now on".to_owned(),
        Decision::Once => "Allowed once".to_owned(),
        Decision::For { minutes } => {
            let envs = request.question.grants.join(" and ");
            format!("Agents can use {envs} for {minutes} minutes")
        }
        Decision::Deny => "Not allowed".to_owned(),
    };
    Ok((text, false))
}

/// Opens a file in the person's editor at a line, and waits for it.
pub fn open_editor(path: &Path, line: usize) -> Result<(), CliError> {
    let is_set = |name: &str| process_env(name).filter(|value| !value.trim().is_empty());
    let usual = if cfg!(windows) { "notepad" } else { "vi" };
    let editor = is_set("VISUAL").or_else(|| is_set("EDITOR"));
    let editor = editor.unwrap_or_else(|| usual.to_owned());
    let mut words = editor.split_whitespace();
    let program = words.next().unwrap_or(usual);
    let status = Command::new(program)
        .args(words)
        .args(editor_arguments(program, &path.to_string_lossy(), line))
        .status();
    match status {
        Ok(_) => Ok(()),
        Err(error) => Err(CliError::io(format!("could not open `{program}`"), error)
            .next_step("set `EDITOR` to the editor you use")),
    }
}

/// How each editor is told about the line.
fn editor_arguments(program: &str, path: &str, line: usize) -> Vec<String> {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    match name.trim_end_matches(".exe").trim_end_matches(".cmd") {
        "code" | "code-insiders" | "codium" | "cursor" | "windsurf" => {
            vec!["-g".to_owned(), format!("{path}:{line}")]
        }
        "hx" | "helix" | "subl" | "zed" => vec![format!("{path}:{line}")],
        "vi" | "vim" | "nvim" | "nano" | "emacs" | "emacsclient" | "micro" | "kak" | "ne" => {
            vec![format!("+{line}"), path.to_owned()]
        }
        _ => vec![path.to_owned()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::agreed::Destination;
    use crate::broker::grants::Grant;
    use crate::config::Paths;
    use crate::output::Output;
    use crate::tui::app::Secret;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    fn read(dir: &tempfile::TempDir, file: &str) -> String {
        fs::read_to_string(dir.path().join(file)).unwrap()
    }

    fn value(text: &str) -> Zeroizing<String> {
        Zeroizing::new(text.to_owned())
    }

    #[test]
    fn saves_one_value_and_nothing_else() {
        let dir = project(&[("apps/web/.env", "# main\nA=1 # first\nB=2\n")]);
        let root = dir.path();
        let (text, changed) = save(root, "apps/web/.env", "A".into(), value("x y")).unwrap();
        assert_eq!(text, "Saved `A` in apps/web/.env");
        assert!(changed);
        let saved = read(&dir, "apps/web/.env");
        assert_eq!(saved, "# main\nA='x y' # first\nB=2\n");
        assert!(!root.join(".gitignore").exists());
        save(root, ".env", "NEW".into(), value("1")).unwrap();
        assert_eq!(read(&dir, ".env"), "NEW=1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(root.join(".env")).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_new_env_file_stays_out_of_git() {
        let dir = project(&[]);
        let git = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "-q"])
            .status();
        assert!(git.unwrap().success());
        save(dir.path(), ".env", "A".into(), value("1")).unwrap();
        assert!(read(&dir, ".gitignore").contains("/.env\n"));
    }

    #[cfg(unix)]
    #[test]
    fn never_writes_through_a_link_that_leads_out() {
        use std::os::unix::fs::symlink;
        let own = project(&[("notes", "mine\n"), ("folder/packages.toml", "mine\n")]);
        let dir = project(&[("shared/.env", "A=1\n")]);
        let root = dir.path();
        symlink(own.path().join("notes"), root.join(".env")).unwrap();
        symlink(own.path().join("folder"), root.join(".envsift")).unwrap();
        fs::create_dir(root.join("web")).unwrap();
        symlink("../shared/.env", root.join("web/.env")).unwrap();

        let error = save(root, ".env", "A".into(), value("2")).unwrap_err();
        assert_eq!(error.message(), ".env leads out of this project");
        assert!(allow(root, "", &[]).is_err());
        assert_eq!(read(&own, "notes"), "mine\n");
        assert_eq!(read(&own, "folder/packages.toml"), "mine\n");
        // One file for several apps is common.
        save(root, "web/.env", "A".into(), value("2")).unwrap();
        assert_eq!(read(&dir, "shared/.env"), "A=2\n");
        // The first time there is no folder yet.
        allow(root, "web", &[]).unwrap();
        assert!(root.join("web").join(DEFAULT_ALLOW_FILE).exists());
    }

    #[test]
    fn reads_and_makes_values() {
        let dir = project(&[
            (".env", "KEY=\"a#b\"\n"),
            (".env.example", "# @generate hex:4\nKEY=\n"),
        ]);
        let root = dir.path();
        assert_eq!(read_value(root, ".env", "KEY").unwrap().as_str(), "a#b");
        let error = read_value(root, ".env", "GONE").unwrap_err();
        assert_eq!(error.message(), "`GONE` is not in .env any more");
        let random = propose(root, "KEY", Some(".env.example")).unwrap();
        assert_eq!(random.len(), 8);
        let random = propose(root, "OTHER_SECRET", None).unwrap();
        assert!(random.len() >= 32, "{}", random.len());
    }

    /// Work before the repository is known, with its state in `own`.
    fn work(own: &Path) -> (Work, mpsc::Receiver<Msg>) {
        let ctx = Context {
            output: Output::plain(),
            paths: Paths {
                config: own.to_path_buf(),
                state: own.to_path_buf(),
            },
            root: own.join("elsewhere"),
        };
        let (sender, inbox) = mpsc::channel();
        let person = Arc::new(Person::for_tests());
        (Work::new(&ctx, person, sender, Arc::default()), inbox)
    }

    #[test]
    fn effects_wait_for_the_repository() {
        let dir = project(&[(".env", "A=1\n")]);
        let own = tempfile::tempdir().unwrap();
        let (mut work, inbox) = work(own.path());
        work.start(Effect::Save {
            file: ".env".to_owned(),
            name: "A".to_owned(),
            value: Secret(value("2")),
        });
        // Nor can it take back what agents may use in a project that it does not know.
        work.start(Effect::Revoke);
        let is_quiet = inbox.recv_timeout(Duration::from_millis(100)).is_err();
        assert!(is_quiet, "an effect did not wait");
        work.found(dir.path());
        loop {
            let msg = inbox.recv_timeout(Duration::from_secs(30)).unwrap();
            if matches!(msg, Msg::Done(Ok((text, _))) if text == "Saved `A` in .env") {
                break;
            }
        }
        assert_eq!(read(&dir, ".env"), "A=2\n");
    }

    #[test]
    fn pauses_agents_before_anything_was_read() {
        let own = tempfile::tempdir().unwrap();
        let (mut work, inbox) = work(own.path());
        for (effect, is_paused) in [(Effect::Pause, true), (Effect::Resume, false)] {
            work.start(effect);
            let msg = inbox.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(matches!(msg, Msg::Done(Ok(_))));
            assert_eq!(pause::since(own.path()).is_some(), is_paused);
        }
    }

    #[test]
    fn many_requests_to_look_at_the_agents_share_the_last_look() {
        let dir = project(&[(".env", "A=1\n")]);
        let own = tempfile::tempdir().unwrap();
        let (mut work, inbox) = work(own.path());
        work.found(dir.path());
        for _ in 0..50 {
            work.look_at_agents();
        }
        pause::pause(&Person::for_tests(), own.path()).unwrap();
        work.look_at_agents();
        // The thread ends with the app, and then so do the messages.
        drop(work);
        let mut looks = 0;
        let mut is_paused = false;
        for msg in inbox {
            if let Msg::News(News::Status(status)) = msg {
                looks += 1;
                is_paused = status.paused.is_some();
            }
        }
        assert!(is_paused, "the last look was too early");
        assert!(looks < 52, "{looks}");
    }

    #[test]
    fn takes_back_environments_and_hosts() {
        let (state, dir) = (tempfile::tempdir().unwrap(), project(&[(".env", "A=1\n")]));
        let (state, root) = (state.path(), dir.path());
        let (nothing, _) = revoke(state, root).unwrap();
        assert_eq!(nothing, "Nothing was allowed");

        let person = Person::for_tests();
        let base = project_base(root).to_string_lossy().into_owned();
        let grants = Grants::for_base(state, &base);
        grants.grant(&person, "production", 15, now_unix()).unwrap();
        let host = Destination {
            key: Some("A".into()),
            host: "a.example".into(),
            from: "A_URL".into(),
            other: None,
        };
        Agreed::for_base(state, &base)
            .add(&person, &[host])
            .unwrap();
        let (text, _) = revoke(state, root).unwrap();
        assert_eq!(text, "Agents have to ask again for production, a.example");
        assert_eq!(grants.list(now_unix()), [] as [Grant; 0]);
        assert_eq!(
            Agreed::for_base(state, &base).list(),
            [] as [Destination; 0]
        );
    }

    #[test]
    fn makes_lines_of_raw_output() {
        let mut lines = Lines::default();
        assert_eq!(lines.add(b"\x1b[32mrea"), [] as [&str; 0]);
        // A color code and a letter can be in two parts.
        assert_eq!(lines.add(b"dy\x1b[3"), [] as [&str; 0]);
        assert_eq!(lines.add(b"9m\r\n10%\r50%\r100%\nnext "), ["ready", "100%"]);
        assert_eq!(lines.add("é".as_bytes().split_at(1).0), [] as [&str; 0]);
        assert_eq!(lines.add(&[0xa9, b'\n']), ["next é"]);
        // Without an end a line does not take all memory.
        let long = lines.add(&vec![b'x'; LONGEST + 1]);
        assert_eq!(long.len(), 1);
        assert_eq!(lines.open, [] as [u8; 0]);
    }

    #[test]
    fn runs_plain_commands_without_a_shell() {
        assert_eq!(words("npm run  dev"), ["npm", "run", "dev"]);
        let line = "NODE_ENV=test node 'a b.js' && echo done";
        let shell = words(line);
        assert_eq!(shell.len(), 3);
        assert_eq!(shell[2], line);
        assert_eq!(words("A=1 node a.js").len(), 3);
    }

    #[test]
    fn opens_web_pages_only() {
        for url in [
            "http://a.example",
            "file:///etc/passwd",
            "https://a.example/&calc",
            "https://a.example/%PATH%",
        ] {
            assert!(browse(url).is_err(), "{url}");
        }
    }

    #[test]
    fn tells_editors_the_line() {
        let arguments = |program: &str| editor_arguments(program, "a.ts", 7);
        assert_eq!(arguments("/usr/bin/nvim"), ["+7", "a.ts"]);
        assert_eq!(arguments("code"), ["-g", "a.ts:7"]);
        assert_eq!(arguments("hx"), ["a.ts:7"]);
        assert_eq!(arguments("ed"), ["a.ts"]);
    }
}
