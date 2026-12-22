//! Starting a lock, and what the rest of envsift needs to know about it.

use std::collections::BTreeSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use directories::BaseDirs;
use envsift_core::parser::parse;
use envsift_core::scrub::{Scrubber, is_sensitive};
use envsift_crypto::team::Team;
use nix::unistd::close;
use rustix::fs::OFlags;
use rustix::process::{Signal, getuid, set_parent_process_death_signal, setsid};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::broker::Broker;
use super::find::{
    EnvFiles, Identity, container_sockets, editor_copies, hard_links, identity, mounts,
    other_paths, socket_folders,
};
use super::folder::Folder;
use super::hidden::Hidden;
use super::inside;
use super::protocol::{Reply, Request, Work, read_reply, send};
use super::{Launch, bubblewrap, namespace, terminal};
use crate::broker::caller::agent_name;
use crate::broker::process::run_captured;
use crate::broker::{policy, project_base};
use crate::commands::{CommandResult, Context};
use crate::config::{Paths, process_env};
use crate::error::{CliError, ExitStatus};
use crate::ops::staged::is_blocked_env_path;
use crate::share::files::{read_optional, write_private};
use crate::share::identities::{IDENTITY_ENV, default_ssh_keys, explicit_identity};
use crate::share::prompt::PASSPHRASE_ENV;
use crate::share::{child, failed};
use crate::telemetry;
use crate::ui::{Page, Pairs, Spinner, Tone, mark, marked, plural, strong};

pub use super::namespace::command_in;

/// First argument of the envsift processes that set up a lock.
pub const HELPER: &str = "__lock";
/// Set for the envsift processes that the broker starts: the folder of the lock they work for.
pub const LOCK_ENV: &str = "ENVSIFT_LOCK";
/// How long git may look through the history.
const GIT_PATIENCE: Duration = Duration::from_secs(3);
/// Longest list of files in it.
const MAX_HISTORY: usize = 1024 * 1024;
/// Asks git for every env file that any commit has, also one that is only in a stash or that was
/// replaced since.
const OLD_VERSIONS: [&str; 13] = [
    "log",
    "--all",
    "--reflog",
    // Otherwise git leaves out branches that changed nothing in the end, and stashes.
    "--full-history",
    "--no-renames",
    "--diff-filter=d",
    "--format=",
    "--name-only",
    "-z",
    "--",
    ":(glob)**/.env*",
    ":(glob)**/*.env",
    ":(glob)**/.dev.vars*",
];

/// What a lock is for and what it hides besides env files. Kept outside the lock, for the
/// envsift processes that start more commands in one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spec {
    /// The repository, or the folder outside of one.
    pub project: PathBuf,
    /// Name of the agent, for questions and the log.
    pub agent: String,
    /// Folders that look empty.
    pub emptied: Vec<PathBuf>,
    /// Files and sockets that cannot be opened.
    pub closed: Vec<PathBuf>,
    /// What stays readable in the emptied folders.
    pub kept: Vec<PathBuf>,
    /// Whether the system has SSH settings that need a copy.
    pub has_ssh_settings: bool,
}

/// This program, for the processes that set up a lock.
pub fn own_program() -> io::Result<PathBuf> {
    let own = env::current_exe()?;
    if own.exists() {
        return Ok(own);
    }
    Err(io::Error::other(
        "envsift was updated while it ran; start it again",
    ))
}

// --------------------------------------------------------------------------------------------
// Outside: `envsift agent run`

/// Runs `command` in a lock.
pub fn run(ctx: &Context, command: &[String]) -> CommandResult {
    let Some((program, arguments)) = command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    if is_inside() {
        return Err(failed("locked_already", "this runs inside a lock already"));
    }
    bubblewrap::find()?;
    close_inherited().map_err(|error| CliError::io("closing files of the shell", error))?;
    let spinner = Spinner::start(ctx.output, "Looking for env files");
    let Prepared {
        broker,
        folder,
        spec,
        secrets,
        mut gaps,
    } = prepare(ctx, program)?;
    test(&folder, &spec, &ctx.root)?;
    gaps.extend(in_git(&folder, &spec)?);
    drop(spinner);

    let mut launch = bubblewrap::launch(&folder, &spec, Some((program, arguments)), &ctx.root)?;
    let mut left_out = Vec::new();
    for (name, value) in env::vars_os() {
        if is_left_out(&name, &value, &secrets) {
            left_out.push(name.to_string_lossy().into_owned());
        } else {
            launch.env(&name, value);
        }
    }
    drop(secrets);
    ctx.output
        .aside(&summary(program, &broker, &spec, &left_out, &gaps));

    let code = if terminal::is_there() {
        terminal::run(&mut launch.command, program)?
    } else {
        let mut child = child::spawn(&mut launch.command, program)?;
        child::wait_for(&mut child, program, true)?
    };
    if broker.stop() {
        return Err(failed(
            "lock_broken",
            "a program in the lock moved envsift's own files",
        )
        .why("envsift stopped everything in the lock and put its files back")
        .next_step("find out which program did this before you start it again"));
    }
    Ok(ExitStatus::Code(code))
}

/// Closes what the shell has open for this program. Whoever has a file or a folder open can read
/// it, whatever the lock shows at its path. Pipes stay: `<(command)` in a shell is one.
fn close_inherited() -> io::Result<()> {
    let open = fs::read_dir("/proc/self/fd")?.flatten();
    let open: Vec<i32> = open
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    for number in open.into_iter().filter(|number| *number > 2) {
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{number}")).unwrap_or_default();
        let file = fs::metadata(format!("/proc/self/fd/{number}"));
        let is_pipe = file.is_ok_and(|file| file.file_type().is_fifo());
        if is_inherited(&info) && !is_pipe {
            close(number)?;
        }
    }
    Ok(())
}

/// Whether a file would also be open in what this program starts. That is never the case for the
/// ones it opened itself.
fn is_inherited(info: &str) -> bool {
    let flags = info.lines().find_map(|line| line.strip_prefix("flags:"));
    let flags = flags.and_then(|flags| u32::from_str_radix(flags.trim(), 8).ok());
    flags.is_some_and(|flags| flags & OFlags::CLOEXEC.bits() == 0)
}

struct Prepared {
    broker: Broker,
    folder: Folder,
    spec: Spec,
    /// Secret values in the env files of the project.
    secrets: Vec<Zeroizing<String>>,
    /// What a program in the lock can still read, for the person: a label and a text.
    gaps: Vec<(&'static str, String)>,
}

fn prepare(ctx: &Context, program: &str) -> Result<Prepared, CliError> {
    let folder = Folder::create().map_err(|error| CliError::io("making the lock", error))?;
    let prepared = prepare_in(folder.clone(), ctx, program);
    if prepared.is_err() {
        folder.remove();
    }
    prepared
}

fn prepare_in(folder: Folder, ctx: &Context, program: &str) -> Result<Prepared, CliError> {
    let making = |error: io::Error| CliError::io("making the lock", error);
    let project = project_base(&ctx.root);
    let spec = spec(ctx, &project, program, &folder)?;
    fs::write(folder.spec(), serde_json::to_vec(&spec)?).map_err(making)?;

    let here = EnvFiles::of_project(&project);
    // Every app can have a policy of its own. Once seen, a program inside cannot delete its rules.
    for folder in &here.folders {
        policy::folders(&ctx.paths.state, folder)?;
    }
    let base = BaseDirs::new();
    let home = base.as_ref().map_or(project.as_path(), BaseDirs::home_dir);
    let elsewhere = EnvFiles::of_home(home);
    let mut files: BTreeSet<PathBuf> = here.files.union(&elsewhere.files).cloned().collect();
    let links = hard_links(&files, &project, home);
    files.extend(links.found);
    // The person has made these links. The ones that a program inside makes do not count.
    let is_elsewhere = |file: &&PathBuf| !file.starts_with(&project);
    let linked = here.files.iter().filter(is_elsewhere).cloned().collect();
    let hidden = Hidden::new(&project, linked, folder.copies(), policy::in_force(ctx)?);
    for file in &files {
        if spec.emptied.iter().any(|folder| file.starts_with(folder)) {
            continue;
        }
        hidden
            .add(file)
            .map_err(|error| CliError::io(format!("hiding {}", file.display()), error))?;
    }
    let secrets = here
        .files
        .iter()
        .flat_map(|file| secrets_in(file))
        .collect();
    let watched = here.folders.into_iter().chain(elsewhere.folders);
    let broker = Broker::start(folder.clone(), spec.clone(), &ctx.paths, hidden, watched);
    let broker = broker.map_err(making)?;
    let unknown = |file: &PathBuf| {
        let name = file.strip_prefix(&project).unwrap_or(file).display();
        let text = format!("another name (hard link) of {name}, in a place nobody searched");
        ("not hidden", text)
    };
    Ok(Prepared {
        broker,
        folder,
        spec,
        secrets,
        gaps: links.incomplete.iter().map(unknown).collect(),
    })
}

/// Env files that git still has a version of, also in a stash. Git shows them to whoever can read
/// the repository, so a lock that hid them would break git. The person has to know.
///
/// Runs in the lock: the configuration of a repository can name programs for git to run.
fn in_git(folder: &Folder, spec: &Spec) -> Result<Option<(&'static str, String)>, CliError> {
    let label = "in git";
    let arguments = OLD_VERSIONS.map(str::to_owned);
    let command = ("git", arguments.as_slice());
    let mut git = bubblewrap::launch(folder, spec, Some(command), &spec.project)?;
    if let Some(path) = env::var_os("PATH") {
        git.env("PATH", path);
    }
    let scrubber = Scrubber::empty();
    let found = run_captured(&mut git, "git", &scrubber, MAX_HISTORY, GIT_PATIENCE)?;
    if found.timed_out || found.truncated {
        let text = "the history is long, look for env files in it with `envsift panic`";
        return Ok(Some((label, text.to_owned())));
    }
    // Without git, or outside a repository, there are none.
    let mut paths: BTreeSet<&str> = found.stdout.split('\0').collect();
    paths.retain(|path| found.exit_code == 0 && !path.is_empty() && is_blocked_env_path(path));
    let Some(first) = paths.first() else {
        return Ok(None);
    };
    let more = match paths.len() {
        1 => String::new(),
        count => format!(" and {}", plural(count - 1, "more file")),
    };
    let text = format!("old versions of {first}{more} stay readable, see `envsift panic`");
    Ok(Some((label, text)))
}

fn spec(ctx: &Context, project: &Path, program: &str, folder: &Folder) -> Result<Spec, CliError> {
    let home = BaseDirs::new().map(|base| base.home_dir().to_path_buf());
    let home = home.unwrap_or_default();
    // A folder that is made later would not be hidden.
    for own in [&ctx.paths.state, &ctx.paths.config] {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(own)
            .map_err(|error| CliError::io(format!("making {}", own.display()), error))?;
    }
    let mut emptied = vec![ctx.paths.state.clone(), ctx.paths.config.clone()];
    // The usual places too, when variables name others.
    if let Ok(usual) = Paths::resolve(&|_: &str| None) {
        emptied.extend([usual.state, usual.config]);
    }
    emptied.extend(editor_copies(&home));
    let runtime = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    emptied.extend(socket_folders(runtime, getuid().as_raw()));

    let mut closed = container_sockets(&home, process_env("DOCKER_HOST").as_deref());
    let mut keys: Vec<PathBuf> = explicit_identity(ctx, None).into_iter().collect();
    if Team::exists(project) || Team::exists(&ctx.root) {
        // They open the team's env files.
        keys.extend(default_ssh_keys());
    }
    closed.extend(keys);

    let table = mounts();
    let everywhere = |paths: Vec<PathBuf>| {
        let mut all: Vec<PathBuf> = paths
            .iter()
            .filter_map(|path| fs::canonicalize(path).ok())
            .flat_map(|path| {
                let others = other_paths(&table, &path);
                std::iter::once(path).chain(others)
            })
            .collect();
        all.sort();
        all.dedup();
        all
    };
    let mut emptied = everywhere(emptied);
    // Hiding the folder of the project would leave nothing to work on.
    emptied.retain(|folder| !project.starts_with(folder) && folder != Path::new("/tmp"));

    let mut kept = vec![telemetry::state_path(&ctx.paths.config)];
    // Git needs these to reach servers and to sign commits. They use keys without showing them.
    kept.extend(env::var_os("SSH_AUTH_SOCK").map(PathBuf::from));
    kept.push(PathBuf::from(format!(
        "/run/user/{}/gnupg",
        getuid().as_raw()
    )));
    kept.retain(|path| {
        let real = fs::canonicalize(path).unwrap_or_default();
        emptied.iter().any(|folder| real.starts_with(folder))
    });
    Ok(Spec {
        project: project.to_path_buf(),
        agent: agent_name(program),
        emptied,
        closed: everywhere(closed),
        kept,
        has_ssh_settings: bubblewrap::copy_ssh_settings(&folder.ssh()),
    })
}

fn secrets_in(file: &Path) -> Vec<Zeroizing<String>> {
    let bytes = fs::read(file).map(Zeroizing::new).unwrap_or_default();
    let mut secrets = Vec::new();
    for entry in parse(&String::from_utf8_lossy(&bytes)).entries {
        let secret = entry
            .readings()
            .filter(|value| is_sensitive(&entry.key, value))
            .map(|value| Zeroizing::new(value.to_owned()));
        secrets.extend(secret);
    }
    secrets
}

/// Whether a variable of the terminal must not get into the lock: it opens something, or tools
/// such as direnv put a value of an env file there.
fn is_left_out(name: &OsStr, value: &OsStr, secrets: &[Zeroizing<String>]) -> bool {
    let is_own = name == PASSPHRASE_ENV || name == IDENTITY_ENV;
    is_own || secrets.iter().any(|secret| value == secret.as_str())
}

/// Starts a lock with nothing in it. The error says more here than on the agent's screen.
fn test(folder: &Folder, spec: &Spec, root: &Path) -> Result<(), CliError> {
    let mut launch = bubblewrap::launch(folder, spec, None, root)?;
    let output = launch
        .command
        .output()
        .map_err(|error| CliError::io("starting bubblewrap", error))?;
    if output.status.success() {
        return Ok(());
    }
    Err(bubblewrap::explain(&String::from_utf8_lossy(
        &output.stderr,
    )))
}

fn summary(
    program: &str,
    broker: &Broker,
    spec: &Spec,
    left_out: &[String],
    gaps: &[(&str, String)],
) -> Page {
    let (here, elsewhere) = broker.hidden().count();
    let mut page = Page::new();
    page.line(mark(Tone::Good) + " Locked in: " + strong(program));
    let mut rows = Pairs::new();
    let mut files = plural(here, "env file");
    if elsewhere > 0 {
        files = format!("{files} here, {elsewhere} in other projects");
    }
    rows.row("hidden", format!("{files}, and EnvSift's own files"));
    if !spec.closed.is_empty() {
        let names = spec.closed.iter().filter_map(|path| path.file_name());
        let names: Vec<_> = names.map(OsStr::to_string_lossy).collect();
        rows.row("closed", names.join(", "));
    }
    if !left_out.is_empty() {
        let names = left_out.join(", ");
        rows.row("left out", format!("{names} (from your terminal)"));
    }
    rows.row(
        "values",
        marked("only through `envsift exec -- <command>` and the MCP server"),
    );
    for (label, text) in gaps {
        rows.row(label, marked(text));
    }
    page.add(rows);
    page
}

// --------------------------------------------------------------------------------------------
// Outside: envsift processes that the broker starts for the inside

/// The lock that this process works for.
fn work() -> Result<Option<(Folder, Spec)>, CliError> {
    let Some(folder) = env::var_os(LOCK_ENV).map(Folder::at) else {
        return Ok(None);
    };
    let reading = |error: io::Error| CliError::io("reading the lock", error);
    let text = fs::read(folder.spec()).map_err(reading)?;
    let spec = serde_json::from_slice(&text)?;
    Ok(Some((folder, spec)))
}

/// Prepares a process that the broker started. It must not leave the project, and must not ask
/// anything in the terminal, which belongs to the agent.
pub fn start_work() -> Result<(), CliError> {
    let Some((_, spec)) = work()? else {
        return Ok(());
    };
    // A broker that was killed cannot stop this process, and nobody would hide new files.
    let _dies_with_broker = set_parent_process_death_signal(Some(Signal::KILL));
    let _session = setsid();
    let here =
        env::current_dir().map_err(|error| CliError::io("opening the current folder", error))?;
    if here.starts_with(&spec.project) {
        return Ok(());
    }
    Err(failed("lock_refused", "this lock is for another project"))
}

/// The agent that this process works for from outside its lock.
pub fn works_for() -> Option<String> {
    env::var_os(LOCK_ENV)?;
    let agent = work().ok().flatten().map(|(_, spec)| spec.agent);
    Some(agent.unwrap_or_else(|| "a locked program".to_owned()))
}

/// The command in a lock, when this process works for a locked agent.
pub fn locked(
    program: &str,
    arguments: &[String],
    folder: &Path,
) -> Result<Option<Launch>, CliError> {
    let Some((lock, spec)) = work()? else {
        return Ok(None);
    };
    let mut launch = bubblewrap::launch(&lock, &spec, Some((program, arguments)), folder)?;
    // What the agent has set for the command. This process had no use for it.
    let inherited = env::vars_os().filter(|(name, _)| {
        let name = name.to_string_lossy();
        name.starts_with(super::INSIDE_VARIABLE)
    });
    launch.command.envs(inherited);
    Ok(Some(launch))
}

/// Changes the text of an env file, or makes one. For a locked agent the file is hidden first and
/// then written in place: a new file in its place would be readable for a moment.
pub fn change_env_file(
    path: &Path,
    change: impl FnOnce(&str) -> Result<Zeroizing<String>, CliError>,
) -> Result<(), CliError> {
    let Some((folder, _)) = work()? else {
        let text = read_optional(path)?.unwrap_or_default();
        return write_private(path, change(&text)?.as_bytes());
    };
    let writing = |error: io::Error| CliError::io(format!("writing {}", path.display()), error);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(writing)?;
    // From here on only this open file counts. The agent can put another one at the path.
    let (path, identity) = opened(&file).map_err(writing)?;
    ask_broker(&folder, &Request::Hide { path, identity })?;

    let mut before = Zeroizing::new(String::new());
    file.read_to_string(&mut before).map_err(writing)?;
    let after = change(&before)?;
    replace_content(&mut file, &after).map_err(|error| {
        // A full disk must not cost the values that were there.
        let _restored = replace_content(&mut file, &before);
        writing(error)
    })
}

fn replace_content(file: &mut File, text: &str) -> io::Result<()> {
    file.rewind()?;
    file.write_all(text.as_bytes())?;
    file.set_len(text.len() as u64)?;
    file.sync_all()
}

/// Reads an env file whose values a locked agent wants to use, and says where it really is.
/// `None` without a lock.
///
/// The agent can put a link to any file where envsift looks for env files, also while it looks.
/// So the file is opened once, and what was opened has to belong to the project.
pub fn read_env_file(path: &Path) -> Result<Option<(PathBuf, Zeroizing<String>)>, CliError> {
    let Some((folder, _)) = work()? else {
        return Ok(None);
    };
    let reading = |error: io::Error| CliError::io(format!("reading {}", path.display()), error);
    let mut file = File::open(path).map_err(reading)?;
    let (path, identity) = opened(&file).map_err(reading)?;
    let request = Request::Use {
        path: path.clone(),
        identity,
    };
    ask_broker(&folder, &request)?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.read_to_end(&mut bytes).map_err(reading)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(Some((path, Zeroizing::new(text))))
}

/// The real path of an open file, and which file it is.
fn opened(file: &File) -> io::Result<(PathBuf, Identity)> {
    let found = file.metadata()?;
    if !found.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    Ok((path, identity(&found)))
}

/// Asks the part of envsift that started the lock for something that is only done or refused.
fn ask_broker(folder: &Folder, request: &Request) -> Result<(), CliError> {
    let asking = |error: io::Error| CliError::io("asking the lock", error);
    let mut stream = UnixStream::connect(folder.socket()).map_err(asking)?;
    send(&mut stream, request, &[]).map_err(asking)?;
    match read_reply(&stream, || Ok(())).map_err(asking)? {
        Reply::Done => Ok(()),
        Reply::Refused { reason } => Err(failed("lock_refused", reason)),
        Reply::Hidden { .. } | Reply::Exit { .. } => Err(asking(ErrorKind::InvalidData.into())),
    }
}

// --------------------------------------------------------------------------------------------
// Inside

/// Whether this process runs in a lock.
pub fn is_inside() -> bool {
    Folder::around().is_some()
}

/// Runs `envsift exec` outside, when this is inside a lock.
pub fn exec_outside(ctx: &Context, env: Option<&str>, command: &[String]) -> Option<CommandResult> {
    let work = Work::Exec {
        env: env.map(str::to_owned),
        command: command.to_vec(),
    };
    inside::pass_on(ctx, work)
}

/// Runs `envsift mcp` outside, when this is inside a lock.
pub fn mcp_outside(ctx: &Context) -> Option<CommandResult> {
    inside::pass_on(ctx, Work::Mcp)
}

// --------------------------------------------------------------------------------------------
// Helper processes

/// Runs one of the processes that set up a lock. `None` when the arguments ask for something
/// else.
pub fn helper(arguments: &[OsString]) -> Option<ExitCode> {
    let (marker, arguments) = arguments.get(1..)?.split_first()?;
    if marker != HELPER {
        return None;
    }
    let (kind, arguments) = arguments.split_first()?;
    let result = match (kind.to_str(), arguments) {
        (Some("cover"), [owner, mount]) => namespace::cover(Path::new(owner), Path::new(mount)),
        (Some("enter"), [folder, command @ ..]) => {
            let command = command.strip_prefix(&[OsString::from("--")]);
            inside::enter(&Folder::at(folder), command.unwrap_or_default())
        }
        _ => return None,
    };
    let Err(error) = result else {
        return Some(ExitCode::SUCCESS);
    };
    // Nobody can do anything about a closed stderr.
    let _shown = writeln!(io::stderr(), "envsift: {error}");
    let code = if error.kind() == ErrorKind::NotFound {
        127
    } else {
        126
    };
    Some(ExitCode::from(code))
}
