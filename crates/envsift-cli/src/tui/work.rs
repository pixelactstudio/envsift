//! What the app does outside of itself: reads and writes env files, answers agents, and starts
//! editors, browsers and envsift commands.

use std::fmt::Write as _;
use std::io::{self, BufRead, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;

use envsift_core::envfiles::in_git_repo;
use envsift_core::parser::parse;
use envsift_core::schema;
use envsift_core::time::now_unix;
use zeroize::Zeroizing;

use super::app::{Effect, Msg};
use super::screens::agents::{News, Setup};
use super::screens::variables::Revealed;
use crate::broker::approvals::{Approvals, Decision, Request};
use crate::broker::caller::Person;
use crate::broker::grants::Grants;
use crate::broker::policy::{self, FolderPolicy};
use crate::broker::setup;
use crate::commands::Context;
use crate::commands::report::browser;
use crate::commands::setup::random_for;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::files::{read_optional, write_private, write_public};
use crate::share::{gitignore, merge};
use crate::ui::plural;

/// What an effect says when it worked, and whether files changed.
type Report = Result<(String, bool), CliError>;

/// Carries out effects in the background.
pub struct Work {
    /// The repository that paths are relative to. Empty until it was found.
    root: PathBuf,
    state: PathBuf,
    person: Arc<Person>,
    sender: Sender<Msg>,
}

impl Work {
    pub fn new(ctx: &Context, person: Arc<Person>, sender: Sender<Msg>) -> Self {
        Self {
            root: PathBuf::new(),
            state: ctx.paths.state.clone(),
            person,
            sender,
        }
    }

    /// Notes where the repository is. The first time it also looks at how agents are set up.
    pub fn found(&mut self, root: &Path) {
        if self.root != root {
            self.root = root.to_path_buf();
            self.look_at_setup();
        }
    }

    /// The path of a file of the repository.
    pub fn path(&self, file: &str) -> PathBuf {
        self.root.join(file)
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
    pub fn start(&self, effect: Effect) {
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
            Effect::Document { file, names } => {
                self.send(move || Msg::Done(document(&root, &file, names)));
            }
            Effect::Ignore { file } => self.send(move || {
                let ignored = gitignore::ensure_ignored(&root, &file);
                Msg::Done(ignored.map(|_| (format!("git ignores `{file}` now"), true)))
            }),
            Effect::Browse(url) => self.send(move || Msg::Done(browse(&url))),
            Effect::Answer { request, decision } => {
                let person = Arc::clone(&self.person);
                let queue = Approvals::new(&self.state);
                self.send(move || Msg::Done(answer(&queue, &person, &request, decision)));
                self.look_at_grants();
            }
            Effect::Revoke => {
                let grants = Grants::for_project(&self.state, &root);
                self.send(move || {
                    let revoked = grants.revoke(None);
                    Msg::Done(revoked.map(|envs| {
                        (
                            format!("Agents have to ask again for {}", envs.join(", ")),
                            false,
                        )
                    }))
                });
                self.look_at_grants();
            }
            Effect::Quit
            | Effect::Refresh
            | Effect::Edit { .. }
            | Effect::Copy(_)
            | Effect::Run { .. }
            | Effect::Suspend => {}
        }
    }

    /// Reads which environments agents may use right now.
    fn look_at_grants(&self) {
        let grants = Grants::for_project(&self.state, &self.root);
        self.send(move || {
            // The change that made this necessary is being written at the same time.
            thread::sleep(std::time::Duration::from_millis(300));
            Msg::News(News::Grants(grants.list(now_unix())))
        });
    }

    /// Reads how well the project is set up for agents, and what they may use.
    pub fn look_at_setup(&self) {
        let (state, root) = (self.state.clone(), self.root.clone());
        self.send(move || match look_at_setup(&state, &root) {
            Ok(setup) => Msg::News(News::Setup(setup)),
            Err(error) => Msg::Done(Err(error)),
        });
        self.look_at_grants();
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
        let status = Command::new(program)
            .arg("-C")
            .arg(self.root.join(folder))
            .args(words)
            .status()
            .map_err(|error| CliError::io(format!("could not run `{line}`"), error))?;
        let code = status.code().filter(|code| *code != 0);
        let ended = code.map_or_else(String::new, |code| format!("It ended with code {code}. "));
        print_line(&format!("\n{ended}Press Enter to go back."));
        let _line = io::stdin().lock().read_line(&mut String::new());
        Ok(())
    }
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
    let value = random_for(item).generate();
    let value = value.map_err(|error| CliError::failed("generate", error.to_string()))?;
    Ok(Zeroizing::new(value))
}

/// Writes one value. The rest of the file stays as it is, and git does not get a new file.
fn save(root: &Path, file: &str, name: String, value: Zeroizing<String>) -> Report {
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

/// Adds names without a value to a template.
fn document(root: &Path, file: &str, names: Vec<String>) -> Report {
    let path = root.join(file);
    let old = read_optional(&path)?.unwrap_or_default();
    let known = parse(&old);
    let names = names.into_iter().filter(|name| known.get(name).is_none());
    let new: Vec<(String, Zeroizing<String>)> =
        names.map(|name| (name, Zeroizing::default())).collect();
    let text = merge::apply(&old, &new)?;
    write_public(&path, text.as_bytes())?;
    let count = plural(new.len(), "name");
    Ok((format!("Added {count} to {file}"), true))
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

fn look_at_setup(state: &Path, root: &Path) -> Result<Setup, CliError> {
    let changes = setup::plan(root)?;
    let folders = policy::folders(state, root)?;
    let loose = folders.iter().flat_map(FolderPolicy::untrusted);
    Ok(Setup {
        open_files: changes.iter().map(|change| change.path).collect(),
        loose_rules: loose.map(|change| change.text()).collect(),
    })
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
    use std::fs;

    use super::*;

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

    #[test]
    fn adds_names_to_a_template_once() {
        let dir = project(&[(".env.example", "A=\n")]);
        let names = ["A", "B"].map(str::to_owned).to_vec();
        let (text, _) = document(dir.path(), ".env.example", names).unwrap();
        assert_eq!(text, "Added 1 name to .env.example");
        assert_eq!(read(&dir, ".env.example"), "A=\nB=\n");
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
