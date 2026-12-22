//! Who started envsift: a person at a terminal, an AI agent, or something else.
//!
//! Approvals are only worth something when an agent cannot give them. Agents mark the commands
//! they run with environment variables, and they are an ancestor of those commands, so both are
//! checked: for this process and for every process above it. [`Person`] is the proof that the
//! check passed; granting and approving take one.
//!
//! This stops an agent that follows the easy path. It is not a boundary: programs that run as the
//! same user can hide where they come from. `docs/agents.md` says what that means.

use std::io::{self, IsTerminal};

use crate::error::CliError;
use crate::share::failed;

/// Set for every command that runs with values from the broker.
pub const BROKER_ENV: &str = "ENVSIFT_BROKER";
/// Set on servers and in containers that start their app with `envsift exec`.
pub const UNATTENDED_ENV: &str = "ENVSIFT_UNATTENDED";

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
    ("AI_AGENT", "an AI agent"),
];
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

/// Variables that CI services set.
const CI_VARIABLES: &[&str] = &[
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "CIRCLECI",
    "TF_BUILD",
    "JENKINS_URL",
    "TEAMCITY_VERSION",
    "BITBUCKET_BUILD_NUMBER",
];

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
    /// Looks at this process and the processes above it.
    pub fn detect() -> Self {
        let own = Process {
            arguments: Vec::new(),
            environment: std::env::vars_os()
                .map(|(name, value)| {
                    (
                        name.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
                .collect(),
        };
        identify(&own, &ancestors(), at_terminal())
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
}

/// Refuses `action` (for example `show decrypted values`) to agents and to commands that run with
/// values from the broker. People and scripts may go on.
pub fn refuse_agents(action: &str) -> Result<(), CliError> {
    let caller = Caller::detect();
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
        match Caller::detect() {
            Caller::Person => Ok(Self(())),
            Caller::Agent(name) => Err(needs_person(&format!("this was started by {name}"))),
            Caller::Broker => Err(needs_person("this was started by a command envsift runs")),
            Caller::Unattended | Caller::Unknown => Err(needs_person("there is no terminal here")),
        }
    }

    /// Asks a question in the terminal and returns the answer, trimmed and in lower case. Piped
    /// input is never an answer.
    pub fn ask(&self, question: &str) -> Result<String, CliError> {
        let answer = ask_in_terminal(question)
            .map_err(|error| CliError::io("asking in the terminal", error))?;
        Ok(answer.trim().to_ascii_lowercase())
    }

    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self(())
    }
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
struct Process {
    arguments: Vec<String>,
    environment: Vec<(String, String)>,
}

impl Process {
    /// Whether the variable is set to something other than "no".
    fn has(&self, name: &str) -> bool {
        self.environment
            .iter()
            .any(|(known, value)| known == name && !matches!(value.as_str(), "" | "0" | "false"))
    }

    fn agent_variable(&self) -> Option<&'static str> {
        AGENT_VARIABLES
            .iter()
            .find(|(name, _)| self.has(name))
            .map(|(_, agent)| *agent)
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

    /// Whether this is envsift running something with values, or a command below it.
    fn is_broker(&self) -> bool {
        let runs_commands = self
            .arguments
            .iter()
            .skip(1)
            .take_while(|argument| *argument != "--")
            .any(|argument| matches!(argument.as_str(), "exec" | "run" | "mcp"));
        let envsift = self
            .arguments
            .first()
            .is_some_and(|program| program_name(program) == "envsift");
        self.has(BROKER_ENV) || (envsift && runs_commands)
    }
}

/// `claude` for `/usr/local/bin/claude`, `C:\bin\claude.exe` or `cli/claude.js`.
fn program_name(path: &str) -> String {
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

fn identify(own: &Process, ancestors: &[Process], terminal: bool) -> Caller {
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
    if everyone().any(Process::is_broker) {
        return Caller::Broker;
    }
    if terminal {
        return Caller::Person;
    }
    let unattended = own.has(UNATTENDED_ENV) || CI_VARIABLES.iter().any(|name| own.has(name));
    if unattended {
        Caller::Unattended
    } else {
        Caller::Unknown
    }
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
    let read = |name: &str| std::fs::read(format!("/proc/{pid}/{name}"));
    let stat = read("stat").ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // `<pid> (<name>) <state> <parent> ...`; the name can hold spaces and parentheses.
    let after_name = stat.rsplit_once(')')?.1;
    let parent = after_name.split_whitespace().nth(1)?.parse().ok()?;
    let list = |name: &str| -> Vec<String> {
        // Other users' processes cannot be read. They are not the agent either.
        read(name)
            .unwrap_or_default()
            .split(|byte| *byte == 0)
            .map(|item| String::from_utf8_lossy(item).into_owned())
            .collect()
    };
    let environment = list("environ")
        .iter()
        .filter_map(|item| item.split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    let process = Process {
        arguments: list("cmdline"),
        environment,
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
            arguments: split_command_line(command),
            environment: Vec::new(),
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
        }
    }

    fn agent(name: &str) -> Caller {
        Caller::Agent(name.to_owned())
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
    fn ci_and_servers_have_nobody_to_ask() {
        for variable in ["GITHUB_ACTIONS", UNATTENDED_ENV] {
            let own = process(&[], &[(variable, "true")]);
            assert_eq!(identify(&own, &[], false), Caller::Unattended);
        }
        // Agents set CI=true for ordinary commands, and an agent in CI is still an agent.
        let own = process(&[], &[("CI", "true")]);
        assert_eq!(identify(&own, &[], false), Caller::Unknown);
        let own = process(&[], &[("GITHUB_ACTIONS", "true"), ("CODEX_CI", "1")]);
        assert_eq!(identify(&own, &[], false), agent("Codex"));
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
