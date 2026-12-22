//! Who started envsift: a person at a terminal, an AI agent, or something else.
//!
//! Approvals are only worth something when an agent cannot give them. Agents mark the commands
//! they run with environment variables, and they are an ancestor of those commands, so both are
//! checked: for this process and for every process above it. [`Person`] is the proof that the
//! check passed; granting and approving take one.
//!
//! This stops an agent that follows the easy path. It is not a boundary: programs that run as the
//! same user can hide where they come from. `docs/agents.md` says what that means.

use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::Path;

use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::display::wrap;
use super::lock;
use super::unattended::{Place, is_unattended};
use crate::error::CliError;
use crate::share::failed;
use crate::ui::{stderr_width, stdout_width};

/// Set for every command that runs with values from the broker.
pub const BROKER_ENV: &str = "ENVSIFT_BROKER";
/// Its value when the command has fake keys.
pub const FAKE_KEYS: &str = "fake-keys";

/// Variables that agents set for the commands they run, and the agent's name.
const AGENT_VARIABLES: &[(&str, &str)] = &[
    ("CLAUDE_CODE_CHILD_SESSION", "Claude Code"),
    ("CODEX_SANDBOX", "Codex"),
    ("CODEX_THREAD_ID", "Codex"),
    ("CODEX_CI", "Codex"),
    ("CURSOR_AGENT", "Cursor"),
    ("GEMINI_CLI", "Gemini CLI"),
    ("OPENCODE", "OpenCode"),
    ("COPILOT_CLI", "GitHub Copilot"),
    ("COPILOT_AGENT", "GitHub Copilot"),
    ("COPILOT_AGENT_SESSION_ID", "GitHub Copilot"),
    ("ANTIGRAVITY_AGENT", "Antigravity"),
    ("AUGMENT_AGENT", "Auggie"),
    ("CLINE_ACTIVE", "Cline"),
    ("JUNIE_DATA", "Junie"),
];
/// Agents without a variable of their own set this. Claude Code also sets it, for its commands and
/// for the MCP servers it starts.
const ANY_AGENT_VARIABLE: &str = "AI_AGENT";
/// Claude Code sets this for its commands, and its editor extensions also set it in the terminals
/// people type in. In a terminal it only counts together with other signs.
const CLAUDE_VARIABLE: &str = "CLAUDECODE";

/// Program names of agents, and the npm package some of them run from.
const AGENT_PROGRAMS: &[(&str, &str, &str)] = &[
    ("claude", "@anthropic-ai/claude-code", "Claude Code"),
    ("codex", "@openai/codex", "Codex"),
    ("cursor-agent", "cursor-agent", "Cursor"),
    ("gemini", "@google/gemini-cli", "Gemini CLI"),
    ("opencode", "opencode-ai", "OpenCode"),
    ("copilot", "@github/copilot", "GitHub Copilot"),
    ("amp", "@sourcegraph/amp", "Amp"),
    ("qwen", "@qwen-code/qwen-code", "Qwen Code"),
    ("auggie", "@augmentcode/auggie", "Auggie"),
    ("aider", "aider-chat", "Aider"),
    ("goose", "block-goose", "Goose"),
    ("crush", "@charmland/crush", "Crush"),
    ("droid", "factory-droid", "Droid"),
    ("kiro-cli", "kiro-cli", "Kiro"),
];
/// Programs that run a script named in their first argument.
const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3", "uv", "npx"];

/// How far up the process tree to look.
const MAX_ANCESTORS: usize = 64;

/// Who started this envsift process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// Somebody at a terminal, without any sign of an agent.
    Person,
    /// An AI agent, by name.
    Agent(String),
    /// A command that envsift itself runs with values.
    Broker,
    /// A CI job or a server, where nobody is there to ask.
    Unattended,
    /// Something without a terminal that did not say what it is.
    Unknown,
}

impl Caller {
    /// Looks at this process, the processes above it and where they run. `state` is the state
    /// directory.
    pub fn detect(state: &Path) -> Self {
        Self::detect_in(&Place::here(state))
    }

    fn detect_in(place: &Place) -> Self {
        // Both sides of a lock work for the agent in it, however their processes look.
        if let Some(agent) = lock::works_for() {
            return Self::Agent(agent);
        }
        if lock::is_inside() {
            return Self::Agent("a locked program".to_owned());
        }
        identify(&Process::own(), &ancestors(), at_terminal(), place)
    }

    /// How to name the caller in questions and in the log.
    pub fn label(&self) -> &str {
        match self {
            Self::Person => "a person",
            Self::Agent(name) => name,
            Self::Broker => "a command started by envsift",
            Self::Unattended => "an unattended job",
            Self::Unknown => "an unknown program",
        }
    }

    /// Whether its commands get fake keys without anybody asking for that.
    pub fn gets_fake_keys(&self) -> bool {
        match self {
            Self::Agent(_) => true,
            // A command with fakes must not get to the real keys through another envsift. It can
            // change its own variables, but not those of the processes above it.
            Self::Broker => {
                Process::own().has_fakes() || ancestors().iter().any(Process::has_fakes)
            }
            Self::Person | Self::Unattended | Self::Unknown => false,
        }
    }
}

/// Refuses `action` (for example `show decrypted values`) to agents and to commands that run with
/// values from the broker. People and scripts may go on.
pub fn refuse_agents(action: &str) -> Result<(), CliError> {
    let caller = Caller::detect_in(&Place::default());
    if matches!(caller, Caller::Agent(_) | Caller::Broker) {
        return Err(needs_person(&format!(
            "envsift does not {action} for {}",
            caller.label()
        )));
    }
    Ok(())
}

fn needs_person(reason: &str) -> CliError {
    let message = format!("{reason}; a person has to do this in a terminal they opened themselves");
    failed("needs_person", message)
}

/// Proof that a person is at the keyboard.
#[derive(Debug)]
pub struct Person(());

impl Person {
    /// Checks that a person started envsift in a terminal.
    pub fn at_terminal() -> Result<Self, CliError> {
        match Caller::detect_in(&Place::default()) {
            Caller::Person => Ok(Self(())),
            Caller::Agent(name) => Err(needs_person(&format!("this was started by {name}"))),
            Caller::Broker => Err(needs_person("this was started by a command envsift runs")),
            Caller::Unattended | Caller::Unknown => Err(needs_person("there is no terminal here")),
        }
    }

    /// Asks a question in the terminal and returns the answer, trimmed and in lower case. Piped
    /// input is never an answer.
    pub fn ask(&self, question: &str) -> Result<String, CliError> {
        let question = wrap(question, stdout_width().min(stderr_width()));
        let answer = ask_in_terminal(&question)
            .map_err(|error| CliError::io("asking in the terminal", error))?;
        Ok(answer.trim().to_ascii_lowercase())
    }

    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self(())
    }
}

/// The program that a question is asked for. After it has ended nobody uses an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asker {
    pid: u32,
    /// Tells it from a later process with the same id, where the system says when it started.
    started: String,
    /// The processes of another container cannot be looked at.
    container: String,
}

impl Asker {
    /// For the MCP server that is the server itself. A command can end before it has an answer,
    /// and the agent above it runs it again. `None` when the system does not tell.
    pub fn find(via: &str) -> Option<Self> {
        if cfg!(windows) {
            return None;
        }
        let pid = if via == "mcp" {
            std::process::id()
        } else {
            asker_among(&ancestors())?.pid
        };
        Some(Self {
            pid,
            started: started(pid)?,
            container: container(),
        })
    }

    /// Whether it has ended.
    pub fn is_gone(&self) -> bool {
        self.container == container() && started(self.pid).as_ref() != Some(&self.started)
    }

    /// One that has ended.
    #[cfg(test)]
    pub fn gone() -> Self {
        Self {
            pid: u32::MAX,
            started: String::new(),
            container: container(),
        }
    }
}

/// The agent, or what started the command when no agent is known.
fn asker_among(ancestors: &[Process]) -> Option<&Process> {
    let mut all = ancestors.iter();
    all.find(|process| process.agent_program().is_some())
        .or_else(|| {
            // Agents mark the shells below them, not themselves.
            let mut all = ancestors.iter();
            let marked = all.rposition(|process| process.agent_variable().is_some());
            ancestors.get(marked.map_or(0, |at| at + 1))
        })
}

fn container() -> String {
    let link = fs::read_link("/proc/self/ns/pid");
    link.map_or_else(|_| String::new(), |it| it.to_string_lossy().into_owned())
}

/// When a process started. `None` when it has ended.
#[cfg(target_os = "linux")]
fn started(pid: u32) -> Option<String> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // `<pid> (<name>) <state> <parent> ...`; the name can hold spaces and parentheses.
    let mut after_name = stat.rsplit_once(')')?.1.split_whitespace();
    let has_ended = matches!(after_name.next()?, "Z" | "X");
    let time = after_name.nth(18)?;
    (!has_ended).then(|| time.to_owned())
}

/// The system only says whether the process is there.
#[cfg(all(unix, not(target_os = "linux")))]
fn started(pid: u32) -> Option<String> {
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let pid = Pid::from_raw(i32::try_from(pid).ok()?);
    (kill(pid, None::<Signal>) != Err(Errno::ESRCH)).then(String::new)
}

#[cfg(not(unix))]
fn started(_pid: u32) -> Option<String> {
    Some(String::new())
}

#[cfg(unix)]
fn open_terminal() -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
}

#[cfg(unix)]
fn at_terminal() -> bool {
    let attached =
        io::stdin().is_terminal() || io::stdout().is_terminal() || io::stderr().is_terminal();
    attached && open_terminal().is_ok()
}

#[cfg(unix)]
fn ask_in_terminal(question: &str) -> io::Result<String> {
    use std::io::{BufRead, BufReader, Write};

    let mut terminal = open_terminal()?;
    write!(terminal, "{question} ")?;
    terminal.flush()?;
    let mut answer = String::new();
    BufReader::new(terminal).read_line(&mut answer)?;
    Ok(answer)
}

#[cfg(not(unix))]
fn at_terminal() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

#[cfg(not(unix))]
fn ask_in_terminal(question: &str) -> io::Result<String> {
    use std::io::Write;

    let mut stderr = io::stderr();
    write!(stderr, "{question} ")?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer)
}

/// What is known about a process. Parts that cannot be read are empty.
#[derive(Debug, Clone, Default)]
pub(super) struct Process {
    pub(super) pid: u32,
    /// Path of the program file, where the system tells it.
    pub(super) executable: Option<String>,
    pub(super) arguments: Vec<String>,
    pub(super) environment: Vec<(String, String)>,
}

impl Process {
    /// This process. Only its environment matters.
    pub(super) fn own() -> Self {
        let text = |value: OsString| value.to_string_lossy().into_owned();
        Self {
            environment: std::env::vars_os()
                .map(|(name, value)| (text(name), text(value)))
                .collect(),
            ..Self::default()
        }
    }

    /// Whether the variable is set to something other than "no".
    pub(super) fn has(&self, name: &str) -> bool {
        self.environment
            .iter()
            .any(|(known, value)| known == name && !matches!(value.as_str(), "" | "0" | "false"))
    }

    /// The agent that runs this as a command, by the variables it sets for its commands.
    fn command_of(&self) -> Option<&'static str> {
        AGENT_VARIABLES
            .iter()
            .find(|(name, _)| self.has(name))
            .map(|(_, agent)| *agent)
    }

    fn agent_variable(&self) -> Option<&'static str> {
        let any = || self.has(ANY_AGENT_VARIABLE).then_some("an AI agent");
        self.command_of().or_else(any)
    }

    fn agent_program(&self) -> Option<&'static str> {
        let program = program_name(self.arguments.first()?);
        if let Some((_, _, agent)) = AGENT_PROGRAMS.iter().find(|(name, _, _)| *name == program) {
            return Some(*agent);
        }
        if !INTERPRETERS.contains(&program.as_str()) {
            return None;
        }
        let script = self
            .arguments
            .iter()
            .skip(1)
            .find(|argument| !argument.starts_with('-'))?;
        let path = script.replace('\\', "/");
        let name = program_name(script);
        AGENT_PROGRAMS
            .iter()
            .find(|(program, package, _)| *program == name || path.contains(package))
            .map(|(_, _, agent)| *agent)
    }

    /// Whether this is envsift, and one of `words` is a part of its own command line.
    fn is_envsift_with(&self, words: &[&str]) -> bool {
        let is_envsift = |program: &String| program_name(program) == "envsift";
        self.arguments.first().is_some_and(is_envsift)
            && self
                .arguments
                .iter()
                .skip(1)
                .take_while(|argument| *argument != "--")
                .any(|argument| words.contains(&argument.as_str()))
    }

    /// Whether this is envsift running something with values, or a command below it.
    fn is_broker(&self) -> bool {
        self.has(BROKER_ENV) || self.is_envsift_with(&["exec", "run", "mcp"])
    }

    /// Whether this is envsift running something with fake keys, or a command below it.
    fn has_fakes(&self) -> bool {
        let mut variables = self.environment.iter();
        variables.any(|(name, value)| name == BROKER_ENV && value == FAKE_KEYS)
            || self.is_envsift_with(&["--fake-keys", "mcp"])
    }

    /// Whether this only starts envsift: the npm package, or npx on its way to it.
    fn is_launcher(&self) -> bool {
        // npm shows its whole command line as one argument. On macOS the environment follows.
        let line = self.arguments.join(" ");
        let mut words = line
            .split_whitespace()
            .take_while(|word| !word.contains('='));
        let program = words.next().map(program_name).unwrap_or_default();
        let is_envsift =
            |word: &str| word.starts_with("@envsift/cli") || program_name(word) == "envsift";
        program == "envsift"
            || (["node", "npm", "npx"].contains(&program.as_str()) && words.any(is_envsift))
    }
}

/// The variables in `/proc/<pid>/environ`.
pub(super) fn variables(environ: &[u8]) -> Vec<(String, String)> {
    environ
        .split(|byte| *byte == 0)
        .filter_map(|item| {
            let item = String::from_utf8_lossy(item);
            let (name, value) = item.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// `claude` for `/usr/local/bin/claude`, `C:\bin\claude.exe` or `cli/claude.js`.
pub(super) fn program_name(path: &str) -> String {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    for extension in [".exe", ".cmd", ".js", ".mjs", ".py"] {
        if let Some(stem) = name.strip_suffix(extension) {
            return stem.to_owned();
        }
    }
    name
}

fn identify(own: &Process, ancestors: &[Process], terminal: bool, place: &Place) -> Caller {
    let everyone = || std::iter::once(own).chain(ancestors);
    let agent = ancestors
        .iter()
        .find_map(Process::agent_program)
        .or_else(|| everyone().find_map(Process::agent_variable));
    if let Some(agent) = agent {
        return Caller::Agent(agent.to_owned());
    }
    let typed_by_a_person = terminal && !ancestors.is_empty();
    if !typed_by_a_person && everyone().any(|process| process.has(CLAUDE_VARIABLE)) {
        return Caller::Agent("Claude Code".to_owned());
    }
    if !terminal && is_unattended(own, ancestors, place) {
        return Caller::Unattended;
    }
    if everyone().any(Process::is_broker) {
        return Caller::Broker;
    }
    if terminal {
        Caller::Person
    } else {
        Caller::Unknown
    }
}

/// Whether the label of a caller in the log is the name of an agent.
pub fn is_agent(label: &str) -> bool {
    let others = [
        Caller::Person,
        Caller::Broker,
        Caller::Unattended,
        Caller::Unknown,
    ];
    others.iter().all(|other| other.label() != label)
}

/// Name of the agent that `program` starts, or the program's own name.
pub fn agent_name(program: &str) -> String {
    let process = Process {
        arguments: vec![program.to_owned()],
        ..Process::default()
    };
    let agent = process.agent_program();
    agent.map_or_else(|| program_name(program), str::to_owned)
}

/// Whether the MCP client that started this process may answer for the person who uses it.
///
/// Whatever starts `envsift mcp` can also write answers to it, so the client has to be an agent
/// that started envsift itself and shows questions to a person. Commands that the agent runs are
/// something else: they have a shell or a script in between, or a variable that marks them.
pub fn client_can_answer(root: &Path) -> bool {
    // In a lock, everything can write to the server's input.
    lock::works_for().is_none()
        && stdin_is_connected()
        && started_by_client(&Process::own(), &ancestors())
        && !has_answering_hook(root)
}

fn started_by_client(own: &Process, ancestors: &[Process]) -> bool {
    let mut everyone = std::iter::once(own).chain(ancestors);
    if everyone.any(|process| process.command_of().is_some()) {
        return false;
    }
    let mut above = ancestors
        .iter()
        .skip_while(|process| process.is_launcher())
        .map(Process::agent_program);
    let Some(Some(client)) = above.next() else {
        return false;
    };
    // A client can be several processes, but no other agent runs it.
    above
        .skip_while(|agent| *agent == Some(client))
        .all(|agent| agent.is_none())
}

/// Whether stdin comes from another program, and not from a file with prepared answers.
#[cfg(unix)]
fn stdin_is_connected() -> bool {
    use std::os::unix::fs::FileTypeExt;

    fs::metadata("/dev/stdin").is_ok_and(|stdin| {
        let kind = stdin.file_type();
        kind.is_fifo() || kind.is_socket()
    })
}

#[cfg(not(unix))]
fn stdin_is_connected() -> bool {
    true
}

/// Whether Claude Code has a hook that answers MCP questions instead of the person.
fn has_answering_hook(root: &Path) -> bool {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let base = BaseDirs::new();
    let home = base.as_ref().map(BaseDirs::home_dir);
    root.ancestors().chain(home).any(|folder| {
        ["settings.json", "settings.local.json"]
            .iter()
            .any(|name| hooks_answer(&folder.join(".claude").join(name)))
    })
}

fn hooks_answer(settings: &Path) -> bool {
    let Ok(text) = fs::read_to_string(settings) else {
        return false;
    };
    let Ok(settings) = serde_json::from_str::<Value>(&text) else {
        // Claude Code may understand what envsift does not.
        return true;
    };
    ["Elicitation", "ElicitationResult"]
        .iter()
        .any(|event| settings["hooks"].get(event).is_some())
}

/// The processes above this one, the parent first. Empty when the system does not tell.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ancestors() -> Vec<Process> {
    let mut found = Vec::new();
    let mut pid = std::os::unix::process::parent_id();
    while pid != 0 && found.len() < MAX_ANCESTORS {
        let Some((parent, process)) = read_process(pid) else {
            break;
        };
        found.push(process);
        pid = parent;
    }
    found
}

/// A process and the id of its parent, from `/proc`.
#[cfg(target_os = "linux")]
fn read_process(pid: u32) -> Option<(u32, Process)> {
    let read = |name: &str| fs::read(format!("/proc/{pid}/{name}"));
    let stat = read("stat").ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // `<pid> (<name>) <state> <parent> ...`; the name can hold spaces and parentheses.
    let after_name = stat.rsplit_once(')')?.1;
    let parent = after_name.split_whitespace().nth(1)?.parse().ok()?;
    let executable = fs::read_link(format!("/proc/{pid}/exe")).ok();
    // The environment of other users' processes cannot be read. They are not the agent either.
    let process = Process {
        pid,
        executable: executable.map(|path| path.to_string_lossy().into_owned()),
        arguments: read("cmdline")
            .unwrap_or_default()
            .split(|byte| *byte == 0)
            .map(|item| String::from_utf8_lossy(item).into_owned())
            .collect(),
        environment: variables(&read("environ").unwrap_or_default()),
    };
    Some((parent, process))
}

/// A process and the id of its parent, from `ps`. It prints the environment after the arguments
/// with nothing but spaces in between, which is enough to look for names.
#[cfg(target_os = "macos")]
fn read_process(pid: u32) -> Option<(u32, Process)> {
    // The full path: an agent could put its own `ps` first in PATH.
    let output = std::process::Command::new("/bin/ps")
        .args(["-E", "-ww", "-o", "ppid=", "-o", "command=", "-p"])
        .arg(pid.to_string())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let (parent, command) = text.trim().split_once(char::is_whitespace)?;
    let words: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    let environment = words
        .iter()
        .filter_map(|word| word.split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    let process = Process {
        pid,
        executable: None,
        arguments: words,
        environment,
    };
    Some((parent.parse().ok()?, process))
}

/// The processes above this one, the parent first. Windows does not show their environment.
#[cfg(windows)]
fn ancestors() -> Vec<Process> {
    use std::collections::HashMap;

    const POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
    const LIST: &str = "Get-CimInstance Win32_Process | ForEach-Object { \
        \"$($_.ProcessId)`t$($_.ParentProcessId)`t$($_.CommandLine)\" }";
    let Ok(output) = std::process::Command::new(POWERSHELL)
        .args(["-NoProfile", "-NonInteractive", "-Command", LIST])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let table: HashMap<u32, (u32, &str)> = text
        .lines()
        .filter_map(|line| {
            let mut columns = line.splitn(3, '\t');
            let pid = columns.next()?.trim().parse().ok()?;
            let parent = columns.next()?.trim().parse().ok()?;
            Some((pid, (parent, columns.next().unwrap_or_default().trim())))
        })
        .collect();
    let mut found = Vec::new();
    let mut pid = std::process::id();
    while let Some((parent, _)) = table.get(&pid) {
        let Some((_, command)) = table.get(parent) else {
            break;
        };
        if found.len() == MAX_ANCESTORS {
            break;
        }
        found.push(Process {
            pid: *parent,
            arguments: split_command_line(command),
            ..Process::default()
        });
        pid = *parent;
    }
    found
}

/// The program (which may be quoted) and the arguments of a Windows command line.
#[cfg(windows)]
fn split_command_line(line: &str) -> Vec<String> {
    let quoted = line.strip_prefix('"').and_then(|rest| rest.split_once('"'));
    let (program, rest) = quoted
        .or_else(|| line.split_once(' '))
        .unwrap_or((line, ""));
    let mut words = vec![program.to_owned()];
    words.extend(
        rest.split_whitespace()
            .map(|word| word.trim_matches('"').to_owned()),
    );
    words
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn ancestors() -> Vec<Process> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(arguments: &[&str], environment: &[(&str, &str)]) -> Process {
        Process {
            arguments: arguments.iter().map(|text| (*text).to_owned()).collect(),
            environment: environment
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            ..Process::default()
        }
    }

    /// Who it is on a machine that says nothing about where processes run.
    fn identify(own: &Process, ancestors: &[Process], terminal: bool) -> Caller {
        super::identify(own, ancestors, terminal, &Place::default())
    }

    fn agent(name: &str) -> Caller {
        Caller::Agent(name.to_owned())
    }

    #[test]
    fn fake_keys_are_found_in_the_processes_above() {
        for (arguments, value, expected) in [
            (
                &["envsift", "exec", "--fake-keys", "--", "sh"][..],
                "",
                true,
            ),
            (&["/usr/bin/envsift", "mcp"], "", true),
            (&["sh"], FAKE_KEYS, true),
            (&["sh"], "1", false),
            (&["envsift", "exec", "--", "sh"], "", false),
            // The command does not decide it.
            (&["envsift", "exec", "--", "tool", "--fake-keys"], "", false),
            (&["tool", "--fake-keys"], "", false),
        ] {
            let found = process(arguments, &[(BROKER_ENV, value)]).has_fakes();
            assert_eq!(found, expected, "{arguments:?} {value}");
        }
    }

    #[test]
    fn a_question_is_for_the_agent_and_not_for_its_shell() {
        let named = |pid: u32, name: &str, variables: &[(&str, &str)]| Process {
            pid,
            ..process(&[name], variables)
        };
        let marked = &[("CURSOR_AGENT", "1")][..];
        let asker = |all: &[Process]| asker_among(all).map(|process| process.pid);
        let (sh, zsh) = (named(1, "sh", &[]), named(9, "zsh", &[]));
        let below_claude = [sh.clone(), named(2, "claude", &[]), zsh.clone()];
        assert_eq!(asker(&below_claude), Some(2));
        let (inner, outer) = (named(3, "sh", marked), named(4, "zsh", marked));
        let below_editor = [inner, outer, named(5, "editor", &[]), zsh];
        assert_eq!(asker(&below_editor), Some(5));
        // Nobody knows more than who started it.
        assert_eq!(asker(&[sh]), Some(1));
        assert_eq!(asker(&[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn notices_that_a_process_has_ended() {
        let own = Asker::find("mcp").unwrap();
        assert!(!own.is_gone());
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let asker = Asker {
            pid: child.id(),
            started: started(child.id()).unwrap(),
            container: container(),
        };
        assert!(!asker.is_gone());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(asker.is_gone());
        // Nobody can tell from here.
        let elsewhere = Asker {
            container: "another".into(),
            ..asker
        };
        assert!(!elsewhere.is_gone());
        assert!(Asker::gone().is_gone());
    }

    #[test]
    fn a_shell_in_a_terminal_is_a_person() {
        let own = process(&[], &[("TERM", "xterm")]);
        let shell = [
            process(&["-zsh"], &[("TERM", "xterm")]),
            // A tmux session that is named after an agent is not an agent.
            process(&["tmux", "new", "-s", "claude"], &[]),
        ];
        assert_eq!(identify(&own, &shell, true), Caller::Person);
        assert_eq!(identify(&own, &shell, false), Caller::Unknown);
    }

    #[test]
    fn agents_are_recognized_by_their_variables() {
        for &(variable, name) in AGENT_VARIABLES {
            let own = process(&[], &[(variable, "1")]);
            assert_eq!(identify(&own, &[], true), agent(name), "{variable}");
            assert_eq!(identify(&own, &[], false), agent(name), "{variable}");
        }
        let own = process(&[], &[(ANY_AGENT_VARIABLE, "someagent")]);
        assert_eq!(identify(&own, &[], false), agent("an AI agent"));
        let off = process(&[], &[("CURSOR_AGENT", "0"), ("AI_AGENT", "")]);
        assert_eq!(identify(&off, &[], false), Caller::Unknown);
    }

    #[test]
    fn hiding_the_variables_is_not_enough() {
        let own = process(&[], &[]);
        let marked = [process(&["sh", "-c", "env -u ..."], &[("CODEX_CI", "1")])];
        assert_eq!(identify(&own, &marked, true), agent("Codex"));
        let gemini = "/lib/node_modules/@google/gemini-cli/dist/index.js";
        let programs: [(&[&str], &str); 4] = [
            (&["/home/me/.local/bin/claude", "--resume"], "Claude Code"),
            (&["node", "--no-warnings", gemini], "Gemini CLI"),
            (&["C:\\bin\\codex.exe"], "Codex"),
            (&["python3", "/usr/bin/aider"], "Aider"),
        ];
        for (arguments, name) in programs {
            let above = [process(&["bash"], &[]), process(arguments, &[])];
            assert_eq!(identify(&own, &above, true), agent(name), "{arguments:?}");
        }
    }

    #[test]
    fn editor_terminals_with_the_claude_variable_belong_to_people() {
        let own = process(&[], &[("CLAUDECODE", "1")]);
        let editor = [
            process(&["bash"], &[("CLAUDECODE", "1")]),
            process(&["code"], &[]),
        ];
        assert_eq!(identify(&own, &editor, true), Caller::Person);
        assert_eq!(identify(&own, &editor, false), agent("Claude Code"));
        // When the processes above cannot be seen, the variable decides.
        assert_eq!(identify(&own, &[], true), agent("Claude Code"));
    }

    #[test]
    fn commands_inside_the_broker_are_not_people() {
        let own = process(&[], &[]);
        let brokers: [&[&str]; 3] = [
            &["envsift", "exec", "--", "sh"],
            &["/usr/bin/envsift", "-C", "app", "run", "--", "sh"],
            &["envsift", "mcp"],
        ];
        for arguments in brokers {
            let above = [process(&["sh"], &[]), process(arguments, &[])];
            assert_eq!(
                identify(&own, &above, true),
                Caller::Broker,
                "{arguments:?}"
            );
        }
        let marked = process(&[], &[(BROKER_ENV, "1")]);
        assert_eq!(identify(&marked, &[], true), Caller::Broker);
        let app = [process(&["envsift", "mask", "--", "exec"], &[])];
        assert_eq!(identify(&own, &app, true), Caller::Person);
    }

    #[test]
    fn a_ci_job_has_nobody_to_ask() {
        let machine = Place::of_ci_job();
        let identify =
            |own: &Process, ancestors: &[Process]| super::identify(own, ancestors, false, &machine);
        let own = process(&[], &[("GITHUB_ACTIONS", "true")]);
        let runner = process(&["/actions-runner/bin/Runner.Worker"], &[]);
        let job = [process(&["bash"], &[]), runner.clone()];
        assert_eq!(identify(&own, &job), Caller::Unattended);
        // Also for commands that envsift runs there.
        let exec = process(&["envsift", "exec", "--", "sh"], &[]);
        let nested = [exec, runner.clone()];
        assert_eq!(identify(&own, &nested), Caller::Unattended);
        // The variable alone says nothing, and an agent in CI is still an agent.
        assert_eq!(identify(&own, &[]), Caller::Unknown);
        let codex = [process(&["codex"], &[]), runner];
        assert_eq!(identify(&own, &codex), agent("Codex"));
    }

    /// The environment of an MCP server that Claude Code started.
    const SERVER: &[(&str, &str)] = &[("CLAUDECODE", "1"), ("AI_AGENT", "claude-code")];

    #[test]
    fn a_client_that_starts_envsift_can_answer() {
        let own = process(&[], SERVER);
        let claude = process(&["/home/me/.local/bin/claude", "--resume"], &[]);
        let shell = process(&["-zsh"], &[]);
        assert!(started_by_client(&own, &[claude.clone(), shell.clone()]));
        let script = "/home/me/.npm/_npx/6f/node_modules/.bin/envsift";
        let npx = [
            process(&["node", script, "mcp"], SERVER),
            process(&["npm exec @envsift/cli mcp      "], SERVER),
            claude,
            shell.clone(),
        ];
        assert!(started_by_client(&own, &npx));
        let codex = [
            process(&["/lib/codex"], &[]),
            process(&["node", "/bin/codex"], &[]),
            shell,
        ];
        assert!(started_by_client(&process(&[], &[]), &codex));
    }

    #[test]
    fn nobody_else_can_answer() {
        let own = process(&[], SERVER);
        let claude = process(&["claude"], &[]);
        let shell = process(&["-zsh"], &[]);
        let between: [&[&str]; 5] = [
            &["sh", "-c", "envsift mcp < answers"],
            &["python3", "play_the_client.py"],
            &["node", "play_the_client.js"],
            // Calls itself an agent, but an agent runs it.
            &["node", "claude.js"],
            &["codex"],
        ];
        for arguments in between {
            let tree = [
                process(arguments, &[]),
                process(&["bash"], &[]),
                claude.clone(),
                shell.clone(),
            ];
            assert!(!started_by_client(&own, &tree), "{arguments:?}");
        }
        let unknown = [process(&["my-client"], &[]), shell.clone()];
        assert!(!started_by_client(&own, &unknown));
        assert!(!started_by_client(&own, &[]));
        // A command of the agent, even without a shell in between.
        let command = process(&[], &[("CLAUDE_CODE_CHILD_SESSION", "1")]);
        assert!(!started_by_client(&command, &[claude, shell]));
    }

    #[test]
    fn hooks_cannot_answer_for_the_person() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("apps").join("web");
        fs::create_dir_all(root.path().join(".claude")).unwrap();
        fs::create_dir_all(&app).unwrap();
        for (settings, answers) in [
            (r#"{"hooks":{"Stop":[]}}"#, false),
            (r#"{"hooks":{"Elicitation":[]}}"#, true),
            (r#"{"hooks":{"ElicitationResult":[]}}"#, true),
            (r#"{"hooks":{"Elicitation":[],}}"#, true),
            ("{}", false),
        ] {
            let path = root.path().join(".claude").join("settings.local.json");
            fs::write(&path, settings).unwrap();
            assert_eq!(hooks_answer(&path), answers, "{settings}");
            if answers {
                assert!(has_answering_hook(&app), "{settings}");
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn reads_the_processes_above() {
        let above = ancestors();
        let first = above.first().expect("no parent process");
        assert!(!first.arguments.is_empty(), "{above:?}");
        let path = first.environment.iter().any(|(name, _)| name == "PATH");
        assert!(path, "the environment of the parent is missing");
    }
}
