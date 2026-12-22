//! Deno records what it reads itself, with `DENO_AUDIT_PERMISSIONS`. It empties that file each
//! time one of its processes starts, so envsift reads it through a named pipe and adds what
//! arrives to the trace. Programs that Deno code starts are not in the record.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use envsift_core::parser::parse;
use envsift_core::trace::{EventKind, Runtime, TraceEvent};
use serde::Deserialize;

/// The pipe is read again after `BUSY` when something came, and after twice as long each time
/// nothing did, up to `IDLE`. Deno waits while the pipe is full, so a fixed pause slows it down.
const BUSY: Duration = Duration::from_millis(1);
const IDLE: Duration = Duration::from_millis(50);
/// Reads of the pipe between two writes of the trace, and at the end.
const READS: usize = 64;
const LAST_READS: usize = 4096;

/// Deno's record of one run, collected until this is dropped.
pub struct Audit {
    pipe: PathBuf,
    keeper: Option<Child>,
    done: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Audit {
    /// Makes a named pipe in `dir` and adds what Deno writes there to `trace_file`. `None` where
    /// there are no named pipes.
    #[cfg(unix)]
    pub fn start(dir: &Path, trace_file: &Path, root: &Path) -> io::Result<Option<Self>> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::atomic::AtomicU32;

        use nix::sys::stat::Mode;

        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let pipe = dir.join(format!("deno-{}-{number}.pipe", std::process::id()));
        // One left by a run that was killed.
        let _removed = fs::remove_file(&pipe);
        nix::unistd::mkfifo(&pipe, Mode::S_IRUSR | Mode::S_IWUSR)?;
        // Also a writer, so that the pipe never ends while Deno processes come and go.
        let audit = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(&pipe)?;
        let trace = fs::OpenOptions::new().append(true).open(trace_file)?;
        let done = Arc::new(AtomicBool::new(false));
        let reader = thread::spawn({
            let done = Arc::clone(&done);
            let root = root.to_path_buf();
            move || collect(audit, trace, &root, &done, thread::sleep)
        });
        Ok(Some(Self {
            keeper: keeper(&pipe).ok(),
            pipe,
            done,
            reader: Some(reader),
        }))
    }

    #[cfg(not(unix))]
    pub fn start(_dir: &Path, _trace_file: &Path, _root: &Path) -> io::Result<Option<Self>> {
        Ok(None)
    }

    /// What makes Deno write to the pipe.
    pub fn env(&self) -> [(&'static str, OsString); 2] {
        [
            ("DENO_AUDIT_PERMISSIONS", self.pipe.clone().into()),
            ("DENO_TRACE_PERMISSIONS", "1".into()),
        ]
    }
}

impl Drop for Audit {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            let _ended = reader.join();
        }
        // Killed, not left to see its input end: it would put `/dev/null` where the pipe is.
        if let Some(mut keeper) = self.keeper.take() {
            let _killed = keeper.kill();
            let _ended = keeper.wait();
        }
        let _removed = fs::remove_file(&self.pipe);
    }
}

/// A Deno process that starts after envsift was killed would wait for ever for a reader of the
/// pipe. This shell sees that envsift is gone, however it went, because its input ends. It then
/// puts `/dev/null` in the pipe's place.
#[cfg(unix)]
fn keeper(pipe: &Path) -> io::Result<Child> {
    use std::process::{Command, Stdio};

    // Ctrl-C reaches it too, while envsift still reads the pipe.
    let script = "trap '' HUP INT QUIT TERM; read -r _; ln -sf /dev/null \"$1\"";
    Command::new("/bin/sh")
        .args(["-c", script, "sh"])
        .arg(pipe)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Reads the pipe until `done`, and writes the trace events of what comes. `wait` is the pause
/// between two turns.
fn collect(
    mut audit: impl Read,
    mut trace: impl Write,
    root: &Path,
    done: &AtomicBool,
    mut wait: impl FnMut(Duration),
) {
    let mut log = Log::new(root);
    let mut pending = Vec::new();
    let mut chunk = vec![0; 16 * 1024];
    let mut pause = IDLE;
    loop {
        let last = done.load(Ordering::SeqCst);
        let reads = if last { LAST_READS } else { READS };
        let held = pending.len();
        // The pipe makes no reader wait: an error means that nothing is there.
        for _ in 0..reads {
            match audit.read(&mut chunk) {
                Ok(read @ 1..) => pending.extend_from_slice(&chunk[..read]),
                _ => break,
            }
        }
        pause = if pending.len() > held {
            BUSY
        } else {
            IDLE.min(pause * 2)
        };
        let newline = pending.iter().rposition(|&byte| byte == b'\n');
        let end = newline.map_or(0, |at| at + 1);
        let mut lines = log.events(&String::from_utf8_lossy(&pending[..end]));
        pending.drain(..end);
        if last {
            lines.push_str(&log.repeats());
        }
        // Tracing must never end the command, whatever happens to its record.
        let _written = trace.write_all(lines.as_bytes());
        if last {
            break;
        }
        wait(pause);
    }
}

/// One line of the audit.
#[derive(Deserialize)]
struct Record {
    permission: String,
    value: Option<String>,
    #[serde(default)]
    stack: Vec<String>,
}

/// Turns audit lines into trace lines: each deed when it first happens, and at the end how often
/// it happened again.
struct Log {
    root: PathBuf,
    started: bool,
    /// What was written, with the count of its repeats, by kind, name and caller.
    seen: BTreeMap<(EventKind, Option<String>, String), TraceEvent>,
}

impl Log {
    fn new(root: &Path) -> Self {
        Self {
            // Deno names files by their real path.
            root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
            started: false,
            seen: BTreeMap::new(),
        }
    }

    fn events(&mut self, text: &str) -> String {
        let mut lines = String::new();
        for line in text.lines() {
            let Ok(record) = serde_json::from_str::<Record>(line) else {
                // Counted as unreadable where the trace is read.
                lines.push_str("{\"deno\":\"unreadable\"}\n");
                continue;
            };
            if !self.started {
                self.started = true;
                push(&mut lines, &event(EventKind::Start, "deno".to_owned()));
            }
            let Some(mut found) = self.deed(&record) else {
                continue;
            };
            let name = match found.kind {
                EventKind::Load => found.file.clone(),
                _ => found.var.clone(),
            };
            match self.seen.entry((found.kind, name, found.by.clone())) {
                Entry::Occupied(mut entry) => entry.get_mut().count += 1,
                Entry::Vacant(entry) => {
                    push(&mut lines, &found);
                    found.count = 0;
                    entry.insert(found);
                }
            }
        }
        lines
    }

    fn repeats(&self) -> String {
        let mut lines = String::new();
        for event in self.seen.values().filter(|event| event.count > 0) {
            push(&mut lines, event);
        }
        lines
    }

    /// What a record says the app or a package did, when a trace keeps that.
    fn deed(&self, record: &Record) -> Option<TraceEvent> {
        let value = record.value.as_deref();
        let (kind, var) = match (record.permission.as_str(), value) {
            ("env", Some(name)) if !listed(&record.stack) => (EventKind::Read, Some(name)),
            ("env", None) => (EventKind::Enumerate, None),
            ("read", Some(path)) if is_environ(path) => (EventKind::Enumerate, None),
            ("read", Some(path)) if is_env_file(path) => (EventKind::Load, None),
            _ => return None,
        };
        let (by, place) = caller(&record.stack, &self.root);
        let mut found = event(kind, by);
        found.var = var.map(str::to_owned);
        if let Some((file, line)) = place {
            found.file = Some(file);
            found.line = Some(line);
        }
        if kind == EventKind::Load {
            // For a load, `file` is the env file and `from` the code that read it.
            let path = value?;
            found.from = found.file.replace(path.to_owned());
            let text = fs::read_to_string(self.root.join(path)).unwrap_or_default();
            found.keys = parse(&text).entries.into_iter().map(|it| it.key).collect();
        }
        Some(found)
    }
}

fn event(kind: EventKind, by: String) -> TraceEvent {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let millis = now.map_or(0, |since| since.as_millis());
    TraceEvent {
        kind,
        var: None,
        by,
        file: None,
        line: None,
        runtime: Runtime::Deno,
        // The audit does not say which process it is.
        pid: 0,
        ts: u64::try_from(millis).unwrap_or_default(),
        count: 1,
        keys: Vec::new(),
        program: None,
        from: None,
    }
}

fn push(lines: &mut String, event: &TraceEvent) {
    if let Ok(line) = serde_json::to_string(event) {
        lines.push_str(&line);
        lines.push('\n');
    }
}

/// Node's `process.env` in Deno looks at every variable to list the names. The listing has a
/// record of its own.
fn listed(stack: &[String]) -> bool {
    let look = "getOwnPropertyDescriptor (ext:deno_node/";
    stack.iter().any(|frame| frame.contains(look))
}

fn is_environ(path: &str) -> bool {
    path.starts_with("/proc/") && path.ends_with("/environ")
}

/// The same files as the Node.js hook takes for env files.
fn is_env_file(path: &str) -> bool {
    let name = Path::new(path).file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| name.starts_with(".env"))
}

/// Who the first frame outside Deno belongs to, and where it is.
fn caller(stack: &[String], root: &Path) -> (String, Option<(String, u32)>) {
    let Some((url, line)) = stack.iter().find_map(|frame| location(frame)) else {
        return ("deno".to_owned(), None);
    };
    let (by, file) = if let Some(path) = url.strip_prefix("file://") {
        let path = decode(path);
        let by = package(&path).unwrap_or("app").to_owned();
        let inside = Path::new(&path).strip_prefix(root).ok();
        let shown = inside.and_then(Path::to_str).unwrap_or(&path).to_owned();
        (by, shown)
    } else {
        (remote(url), url.to_owned())
    };
    (by, Some((file, line)))
}

/// The URL and line of `file:///a.ts:2:10` or `name (https://host/a.ts:1:2)`.
fn location(frame: &str) -> Option<(&str, u32)> {
    let schemes = ["file://", "https://", "http://"];
    let start = schemes.iter().filter_map(|it| frame.find(it)).min()?;
    let rest = frame[start..].trim_end().trim_end_matches(')');
    let (rest, _column) = rest.rsplit_once(':')?;
    let (url, line) = rest.rsplit_once(':')?;
    Some((url, line.parse().ok()?))
}

/// The npm package a file is part of: in `node_modules`, or in Deno's cache.
fn package(path: &str) -> Option<&str> {
    let after = |folder: &str| path.rfind(folder).map(|at| &path[at + folder.len()..]);
    if let Some(rest) = after("/node_modules/") {
        return Some(split_name(rest).0);
    }
    // The cache has `npm/<registry>/<name>/<version>/`.
    let (registry, rest) = after("/npm/")?.split_once('/')?;
    let (name, below) = split_name(rest);
    let versioned = below.starts_with(|c: char| c.is_ascii_digit());
    (registry.contains('.') && versioned).then_some(name)
}

/// `name` or `@scope/name` at the start of `path`, and what follows.
fn split_name(path: &str) -> (&str, &str) {
    let scoped = usize::from(path.starts_with('@'));
    let slash = path.match_indices('/').nth(scoped);
    slash.map_or((path, ""), |(at, _)| (&path[..at], &path[at + 1..]))
}

/// Code from a URL: a JSR or `deno.land` package, or else the site it comes from.
fn remote(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let mut parts = rest.split('/');
    let host = parts.next().unwrap_or_default();
    match (host, parts.next(), parts.next()) {
        ("jsr.io", Some(scope), Some(name)) => format!("{scope}/{name}"),
        ("deno.land", Some("x"), Some(name)) => {
            let name = name.split('@').next().unwrap_or(name);
            format!("deno.land/x/{name}")
        }
        _ => host.to_owned(),
    }
}

/// The path of a `file://` URL, with `%20` and the like read.
fn decode(path: &str) -> String {
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail.get(..2).filter(|_| *first == b'%');
        let hex = hex.and_then(|hex| std::str::from_utf8(hex).ok());
        if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            bytes.push(byte);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use envsift_core::trace::parse_jsonl;

    use super::*;

    /// Lines as Deno 2.9 writes them, paths shortened.
    const AUDIT: &str = r#"
{"v":1,"permission":"env","value":"API_TOKEN","stack":["Object.getEnv [as get] (ext:deno_os/30_os.js:1:1291)","file:///my%20app/main.ts:2:10"]}
{"v":1,"permission":"env","value":"PEEK_KEY","stack":["Object.get (ext:deno_node/_process/process.ts:1:1360)","module.exports (file:///p/node_modules/@a/peek/index.js:1:37)"]}
{"v":1,"permission":"env","value":null,"stack":["createDebug (file:///c/npm/registry.npmjs.org/debug/4.4.3/src/node.js:124:30)"]}
{"v":1,"permission":"env","value":"HOME","stack":["Object.getOwnPropertyDescriptor (ext:deno_node/_process/process.ts:1:1498)","file:///p/main.ts:7:8"]}
{"v":1,"permission":"read","value":".env","stack":["load (https://jsr.io/@std/dotenv/0.225.8/mod.ts:280:20)"]}
{"v":1,"permission":"read","value":"file:///p/w.ts","stack":["file:///p/main.ts:6:41"]}
{"v":1,"permission":"env","value":"API_TOKEN","stack":["file:///my%20app/main.ts:9:1"]}
"#;

    #[test]
    fn turns_the_audit_into_trace_events() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=one\nB=two\n").unwrap();
        let mut log = Log::new(dir.path());
        let first = parse_jsonl(&log.events(AUDIT.trim_start())).events;
        let shown: Vec<_> = first
            .iter()
            .map(|it| (it.kind, it.by.as_str(), it.var.as_deref()))
            .collect();
        let expected = [
            (EventKind::Start, "deno", None),
            (EventKind::Read, "app", Some("API_TOKEN")),
            (EventKind::Read, "@a/peek", Some("PEEK_KEY")),
            (EventKind::Enumerate, "debug", None),
            (EventKind::Load, "@std/dotenv", None),
        ];
        assert_eq!(shown, expected);
        assert_eq!(first[1].file.as_deref(), Some("/my app/main.ts"));
        assert_eq!(first[1].line, Some(2));
        assert_eq!(first[4].file.as_deref(), Some(".env"));
        assert_eq!(first[4].keys, ["A", "B"]);
        let again = parse_jsonl(&log.repeats()).events;
        assert_eq!(again.len(), 1);
        let found = (again[0].var.as_deref(), again[0].count);
        assert_eq!(found, (Some("API_TOKEN"), 1));
    }

    #[test]
    fn keeps_a_line_it_cannot_read_as_one() {
        let lines = Log::new(Path::new("/p")).events("{\"permission\":");
        assert_eq!(parse_jsonl(&lines).skipped, 1);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_what_every_process_writes_to_the_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let trace = dir.path().join("trace.jsonl");
        fs::write(&trace, "").unwrap();
        let audit = Audit::start(dir.path(), &trace, dir.path())
            .unwrap()
            .unwrap();
        let pipe = PathBuf::from(&audit.env()[0].1);
        let line = "{\"permission\":\"env\",\"value\":\"A\",\"stack\":[]}\n";
        // As Deno opens it: each time emptying what a file would hold.
        fs::write(&pipe, line).unwrap();
        fs::write(&pipe, line).unwrap();
        drop(audit);
        let events = parse_jsonl(&fs::read_to_string(&trace).unwrap()).events;
        let kinds: Vec<_> = events.iter().map(|it| it.kind).collect();
        assert_eq!(kinds, [EventKind::Start, EventKind::Read, EventKind::Read]);
        assert!(!pipe.exists());
    }

    #[cfg(unix)]
    #[test]
    fn leaves_no_pipe_to_wait_for_once_envsift_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let trace = dir.path().join("trace.jsonl");
        fs::write(&trace, "").unwrap();
        let mut audit = Audit::start(dir.path(), &trace, dir.path())
            .unwrap()
            .unwrap();
        let pipe = PathBuf::from(&audit.env()[0].1);
        let mut keeper = audit.keeper.take().unwrap();
        // Its input ends when envsift does, also by `kill -9`.
        drop(keeper.stdin.take());
        assert!(keeper.wait().unwrap().success());
        assert_eq!(fs::read_link(&pipe).unwrap(), Path::new("/dev/null"));
    }

    /// A pipe that has one piece, or nothing, each time it is read.
    struct Script(VecDeque<Option<&'static str>>);

    impl Read for Script {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some(piece) = self.0.pop_front().flatten() else {
                return Err(io::ErrorKind::WouldBlock.into());
            };
            buffer[..piece.len()].copy_from_slice(piece.as_bytes());
            Ok(piece.len())
        }
    }

    /// Deno waits while the pipe is full, so a long pause after something came slows it down.
    #[test]
    fn reads_the_pipe_again_soon_while_something_comes() {
        let pipe = Script([Some("x\n"), None, Some("x\n")].into());
        let done = AtomicBool::new(false);
        let mut pauses = Vec::new();
        collect(pipe, io::sink(), Path::new("/p"), &done, |pause| {
            pauses.push(pause.as_millis());
            done.store(pauses.len() == 9, Ordering::SeqCst);
        });
        assert_eq!(pauses, [1, 1, 2, 4, 8, 16, 32, 50, 50]);
    }
}
