//! Takes secrets out of the chats and file copies that AI tools keep, and puts them back.
//!
//! Only plain text is changed, by writing `*` over each copy of a secret, so a file keeps its
//! length and a tool that adds to it goes on as before. A copy of the file is kept first.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use aho_corasick::AhoCorasick;
use envsift_core::scrub::encoded_forms;
use envsift_core::time::{iso_from_unix, now_unix};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::ai::{self, AiFile, Tool};
use super::known::Searcher;
use crate::error::CliError;
use crate::share::files::write_private;

/// Values shorter than this are only taken out as whole words, as the search finds them.
const MIN_ANYWHERE: usize = 12;

/// Larger files are left as they are.
const MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Folder of the copies, in the state folder.
pub const FOLDER: &str = "redacted";

/// The list of the copies in a folder of them.
pub const MANIFEST: &str = "files.json";

const OPEN: &str = "a running program has it open";
const UNKNOWN: &str = "cannot tell whether a program has it open: is `lsof` installed?";

/// Finds every written form of some secrets.
pub struct Finder {
    matcher: AhoCorasick,
    /// Whether each pattern only counts as a whole word.
    whole: Vec<bool>,
}

impl Finder {
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Result<Self, CliError> {
        let mut forms = Zeroizing::new(Vec::new());
        let mut whole = Vec::new();
        for value in values {
            for form in encoded_forms(value) {
                whole.push(form.len() < MIN_ANYWHERE);
                forms.push(form);
            }
        }
        let matcher = AhoCorasick::new(forms.iter())
            .map_err(|error| CliError::failed("redact", error.to_string()))?;
        Ok(Self { matcher, whole })
    }

    /// Where `bytes` hold a secret, in order, with places that touch joined.
    pub fn places(&self, bytes: &[u8]) -> Vec<Range<usize>> {
        let alone = |start: usize, end: usize| {
            let letter = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphanumeric);
            !letter(bytes[..start].last()) && !letter(bytes.get(end))
        };
        let mut found: Vec<Range<usize>> = self
            .matcher
            .find_overlapping_iter(bytes)
            .filter(|at| !self.whole[at.pattern().as_usize()] || alone(at.start(), at.end()))
            .map(|at| at.range())
            .collect();
        found.sort_by_key(|at| at.start);
        let mut joined: Vec<Range<usize>> = Vec::new();
        for at in found {
            match joined.last_mut() {
                Some(last) if at.start <= last.end => last.end = last.end.max(at.end),
                _ => joined.push(at),
            }
        }
        joined
    }
}

/// A file to take secrets out of. It is read again when it is changed, so that a plan of many
/// large chats holds none of them.
pub struct Change {
    pub path: PathBuf,
    /// Where the secrets are.
    pub places: Vec<Range<usize>>,
    /// Length and hash of what was read.
    len: usize,
    hash: u64,
}

impl Change {
    /// The file as it is now, if that is still what was planned.
    fn read_again(&self) -> Result<Zeroizing<Vec<u8>>, &'static str> {
        let now = fs::read(&self.path).map(Zeroizing::new).ok();
        let same = |now: &Zeroizing<Vec<u8>>| now.len() == self.len && hash(now) == self.hash;
        now.filter(same).ok_or("changed since it was read")
    }
}

/// Tells one version of a file from another within one run.
fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

/// What would change, and the files that hold a secret but stay as they are, with why.
#[derive(Default)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub kept: Vec<(PathBuf, &'static str)>,
}

/// Reads the files of the AI tools and says what would change. `held` are the files the search
/// found a secret in: each of those is in the plan, to change or to keep.
pub(crate) fn plan(files: &[AiFile], held: &HashSet<PathBuf>, finder: &Finder) -> Plan {
    let mut plan = Plan::default();
    let theirs = files
        .iter()
        .filter(|file| file.tool.is_some_and(|tool| tool != Tool::VsCode));
    for file in theirs {
        let path = &file.path;
        let holds = held.contains(path);
        let large = (file.bytes > MAX_BYTES).then_some("too large: delete the chat in the tool");
        // These are not read: what the search found says whether they hold a secret.
        if let Some(why) = file.kept_reason().or(large) {
            if holds {
                plan.kept.push((path.clone(), why));
            }
            continue;
        }
        let Ok(before) = fs::read(path).map(Zeroizing::new) else {
            if holds {
                plan.kept.push((path.clone(), "cannot be read"));
            }
            continue;
        };
        let places = finder.places(&before);
        if places.is_empty() {
            if holds {
                let why = "written in a way that envsift cannot rewrite";
                plan.kept.push((path.clone(), why));
            }
            continue;
        }
        let after = Zeroizing::new(starred(&before, &places));
        if !still_reads(path, &before, &after) {
            let why = "rewriting it would break its JSON: delete the chat in the tool";
            plan.kept.push((path.clone(), why));
            continue;
        }
        plan.changes.push(Change {
            path: path.clone(),
            places,
            len: before.len(),
            hash: hash(&before),
        });
    }
    plan
}

/// `bytes` with `*` over the places. Line breaks stay.
fn starred(bytes: &[u8], places: &[Range<usize>]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for place in places {
        for byte in &mut out[place.clone()] {
            if !matches!(byte, b'\n' | b'\r') {
                *byte = b'*';
            }
        }
    }
    out
}

/// Whether a tool that could read `before` as JSON can still read `after`.
fn still_reads(path: &Path, before: &[u8], after: &[u8]) -> bool {
    let json = |text: &[u8]| serde_json::from_slice::<IgnoredAny>(text).is_ok();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.contains(".jsonl") {
        let old = before.split(|&byte| byte == b'\n');
        let new = after.split(|&byte| byte == b'\n');
        return old
            .zip(new)
            .all(|(old, new)| old == new || !json(old) || json(new));
    }
    !json(before) || json(after)
}

/// What [`apply`] did.
#[derive(Default)]
pub struct Done {
    /// The files changed, with the number of places in each.
    pub changed: Vec<(PathBuf, usize)>,
    /// The files left alone, with why.
    pub skipped: Vec<(PathBuf, String)>,
    /// The folder with the copies, when one was kept.
    pub backup: Option<PathBuf>,
}

/// A copy in a backup folder and the file it is of.
#[derive(Serialize, Deserialize)]
struct Copied {
    file: PathBuf,
    copy: String,
}

/// Takes the secrets out of the planned files, after keeping a copy of each in a new folder of
/// `backups`. A file that changed since it was read, or that a program has open, stays.
pub fn apply(changes: &[Change], backups: &Path) -> Result<Done, CliError> {
    let paths: Vec<PathBuf> = changes.iter().map(|change| change.path.clone()).collect();
    let open = opened(&paths);
    let now = iso_from_unix(now_unix()).replace(':', "");
    let unique = Uuid::new_v4().simple().to_string();
    let folder = backups.join(format!("{now}-{}", &unique[..6]));
    let mut done = Done::default();
    let mut copies = Vec::new();
    // One file at a time is read, and held.
    for (number, change) in changes.iter().enumerate() {
        let path = &change.path;
        let before = match &open {
            None => Err(UNKNOWN),
            Some(open) if open.contains(path) => Err(OPEN),
            Some(_) => change.read_again(),
        };
        let before = match before {
            Ok(before) => before,
            Err(why) => {
                done.skipped.push((path.clone(), why.to_owned()));
                continue;
            }
        };
        let copy = match path.extension() {
            Some(extension) => format!("{number}.{}", extension.to_string_lossy()),
            None => number.to_string(),
        };
        private_folder(&folder)
            .map_err(|error| CliError::io("making the folder for the copies", error))?;
        write_private(&folder.join(&copy), &before)?;
        copies.push(Copied {
            file: path.clone(),
            copy,
        });
        let list = serde_json::to_vec_pretty(&copies)
            .map_err(|error| CliError::failed("redact", error.to_string()))?;
        write_private(&folder.join(MANIFEST), &list)?;
        done.backup = Some(folder.clone());
        let after = Zeroizing::new(starred(&before, &change.places));
        match rewrite(path, |file| write_places(file, &after, &change.places)) {
            Ok(()) => done.changed.push((path.clone(), change.places.len())),
            Err(error) => {
                let why = format!("could not be written: {error}");
                done.skipped.push((path.clone(), why));
            }
        }
    }
    Ok(done)
}

/// The changed files in which the search still finds one of the `values`, written in a way that
/// was not rewritten.
pub fn still_holding(
    done: &Done,
    files: &[AiFile],
    searcher: &Searcher,
    values: &[&str],
) -> Vec<PathBuf> {
    let changed: Vec<AiFile> = files
        .iter()
        .filter(|file| done.changed.iter().any(|(path, _)| *path == file.path))
        .cloned()
        .collect();
    let (hits, _) = ai::scan(&changed, searcher, &mut |_, _| {});
    let holds = hits
        .into_iter()
        .filter(|hit| values.contains(&hit.found.value.as_str()));
    let mut still: Vec<PathBuf> = holds.map(|hit| hit.path).collect();
    still.dedup();
    still
}

/// A folder that only its owner can enter.
fn private_folder(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

/// Writes into the file and leaves the time it was last changed, which tools sort chats by.
fn rewrite(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let changed = fs::metadata(path)?.modified()?;
    let mut file = OpenOptions::new().write(true).open(path)?;
    write(&mut file)?;
    file.set_times(FileTimes::new().set_modified(changed))?;
    file.sync_all()
}

/// Writes the `places` of `bytes` over the same places of the file, which keeps its length.
fn write_places(file: &mut File, bytes: &[u8], places: &[Range<usize>]) -> io::Result<()> {
    for place in places {
        let start = u64::try_from(place.start).unwrap_or(u64::MAX);
        file.seek(SeekFrom::Start(start))?;
        file.write_all(&bytes[place.clone()])?;
    }
    Ok(())
}

/// The copies that [`apply`] kept in one folder.
pub struct Backup {
    folder: PathBuf,
    copies: Vec<Copied>,
}

/// What [`Backup::restore`] did.
#[derive(Default)]
pub struct Restored {
    pub files: Vec<PathBuf>,
    pub skipped: Vec<(PathBuf, String)>,
}

impl Backup {
    pub fn open(folder: &Path) -> Result<Self, CliError> {
        let list = fs::read(folder.join(MANIFEST)).ok();
        let copies: Option<Vec<Copied>> = list.and_then(|list| serde_json::from_slice(&list).ok());
        // A folder that somebody else made must not name files outside it.
        let plain = |copied: &Copied| {
            let name = Path::new(&copied.copy).file_name();
            name == Some(OsStr::new(&copied.copy))
        };
        let Some(copies) = copies.filter(|copies| copies.iter().all(plain)) else {
            let message = format!("no copies of envsift in {}", folder.display());
            return Err(CliError::Usage(message));
        };
        Ok(Self {
            folder: folder.to_path_buf(),
            copies,
        })
    }

    /// The files there are copies of.
    pub fn files(&self) -> impl ExactSizeIterator<Item = &Path> {
        self.copies.iter().map(|copied| copied.file.as_path())
    }

    /// Writes the copies back. A file that changed otherwise than by adding to it, or that a
    /// program has open, stays.
    pub fn restore(&self) -> Result<Restored, CliError> {
        let paths: Vec<PathBuf> = self.files().map(Path::to_path_buf).collect();
        let open = opened(&paths);
        let mut restored = Restored::default();
        for copied in &self.copies {
            let path = &copied.file;
            let why = match &open {
                None => Some(UNKNOWN),
                Some(open) if open.contains(path) => Some(OPEN),
                Some(_) => None,
            };
            if let Some(why) = why {
                restored.skipped.push((path.clone(), why.to_owned()));
                continue;
            }
            let copy = fs::read(self.folder.join(&copied.copy))
                .map(Zeroizing::new)
                .map_err(|error| CliError::io("reading a copy", error))?;
            let now = fs::read(path).map(Zeroizing::new);
            if !now.is_ok_and(|now| starred_from(&now, &copy)) {
                let why = "changed since the secrets were taken out";
                restored.skipped.push((path.clone(), why.to_owned()));
                continue;
            }
            // From the start and without cutting it off, so that what was added after stays.
            match rewrite(path, |file| file.write_all(&copy)) {
                Ok(()) => restored.files.push(path.clone()),
                Err(error) => {
                    let why = format!("could not be written: {error}");
                    restored.skipped.push((path.clone(), why));
                }
            }
        }
        Ok(restored)
    }
}

/// Whether `now` is `then` with secrets starred out, and maybe more added after it.
fn starred_from(now: &[u8], then: &[u8]) -> bool {
    let same = |(now, then): (&u8, &u8)| now == then || *now == b'*';
    now.len() >= then.len() && now.iter().zip(then).all(same)
}

/// The files of `paths` that a running program has open, `None` when that cannot be told.
#[cfg(not(windows))]
fn opened(paths: &[PathBuf]) -> Option<HashSet<PathBuf>> {
    use std::collections::HashMap;
    use std::process::Command;

    // The system names files with their links resolved.
    let real: HashMap<PathBuf, &PathBuf> = paths
        .iter()
        .map(|path| {
            (
                fs::canonicalize(path).unwrap_or_else(|_| path.clone()),
                path,
            )
        })
        .collect();
    let asked = |name: &Path| real.get(name).map(|path| (*path).clone());
    if Path::new("/proc/self/fd").is_dir() {
        let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
        let handles = processes
            .filter_map(|process| fs::read_dir(process.path().join("fd")).ok())
            .flatten()
            .flatten();
        let targets = handles.filter_map(|handle| fs::read_link(handle.path()).ok());
        return Some(targets.filter_map(|target| asked(&target)).collect());
    }
    // macOS has no `/proc`. `lsof` names each open file on a line that starts with `n`.
    let output = Command::new("lsof")
        .args(["-F", "n", "--"])
        .args(real.keys())
        .output()
        .ok()?;
    let lines = String::from_utf8_lossy(&output.stdout);
    let names = lines.lines().filter_map(|line| line.strip_prefix('n'));
    Some(names.filter_map(|name| asked(Path::new(name))).collect())
}

/// The files of `paths` that a running program has open.
#[cfg(windows)]
fn opened(paths: &[PathBuf]) -> Option<HashSet<PathBuf>> {
    use std::os::windows::fs::OpenOptionsExt;

    // Opening a file without sharing it fails while a program has it open.
    let busy = |path: &&PathBuf| {
        let alone = OpenOptions::new().read(true).share_mode(0).open(path);
        alone.is_err()
    };
    Some(paths.iter().filter(busy).cloned().collect())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use envsift_crypto::encoding::b64_encode_no_pad;

    use super::*;
    use crate::ops::ai::How;

    fn password() -> String {
        ["Vd8!pLq2", "+xWm5rTz"].concat()
    }

    fn file(path: &Path, how: How) -> AiFile {
        AiFile {
            tool: Some(Tool::ClaudeCode),
            path: path.to_path_buf(),
            how,
            project: None,
            bytes: fs::metadata(path).unwrap().len(),
        }
    }

    #[test]
    fn takes_secrets_out_keeps_a_copy_and_puts_them_back() {
        let dir = tempfile::tempdir().unwrap();
        let password = password();
        let encoded = b64_encode_no_pad(password.as_bytes());
        let chat = dir.path().join("chat.jsonl");
        let said = format!("use {password} or {encoded}");
        let line = format!("{}\n", serde_json::json!({ "content": said }));
        fs::write(&chat, &line).unwrap();
        let written = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let changed = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        let chats = OpenOptions::new().write(true).open(&chat).unwrap();
        chats
            .set_times(FileTimes::new().set_modified(written))
            .unwrap();
        drop(chats);
        let config = dir.path().join("settings.json");
        fs::write(&config, format!(r#"{{"token": "{password}"}}"#)).unwrap();
        let files = [file(&chat, How::History), file(&config, How::Config)];
        let held = HashSet::from([chat.clone(), config.clone()]);
        let finder = Finder::new([password.as_str()]).unwrap();

        let found = plan(&files, &held, &finder);
        assert_eq!(found.changes.len(), 1);
        assert_eq!(found.kept.len(), 1);
        assert_eq!(found.kept[0].0, config);
        let done = apply(&found.changes, &dir.path().join("redacted")).unwrap();
        assert_eq!(done.changed, [(chat.clone(), 2)]);
        assert_eq!(changed(&chat), written);
        let text = fs::read_to_string(&chat).unwrap();
        assert!(
            !text.contains(&password) && !text.contains(&encoded),
            "{text}"
        );
        assert_eq!(text.len(), line.len());
        serde_json::from_str::<serde_json::Value>(&text).unwrap();
        assert!(fs::read_to_string(&config).unwrap().contains(&password));

        // What a tool added since stays.
        let mut chats = OpenOptions::new().append(true).open(&chat).unwrap();
        chats.write_all(b"{\"more\": 1}\n").unwrap();
        drop(chats);
        let backup = Backup::open(&done.backup.unwrap()).unwrap();
        let added = changed(&chat);
        let restored = backup.restore().unwrap();
        assert_eq!(restored.files, std::slice::from_ref(&chat));
        assert_eq!(changed(&chat), added);
        let text = fs::read_to_string(&chat).unwrap();
        assert_eq!(text, format!("{line}{{\"more\": 1}}\n"));

        // A file that was rewritten is not overwritten.
        fs::write(&chat, "something else entirely\n").unwrap();
        assert_eq!(backup.restore().unwrap().skipped.len(), 1);
    }

    #[test]
    fn leaves_a_file_that_changed_or_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let password = password();
        let chat = dir.path().join("chat.txt");
        fs::write(&chat, format!("password: {password}\n")).unwrap();
        let held = HashSet::from([chat.clone()]);
        let finder = Finder::new([password.as_str()]).unwrap();
        let backups = dir.path().join("redacted");

        let found = plan(&[file(&chat, How::History)], &held, &finder);
        fs::write(&chat, format!("password: {password}\nand more\n")).unwrap();
        let done = apply(&found.changes, &backups).unwrap();
        let changed = (done.changed.len(), done.backup.as_deref());
        assert_eq!(changed, (0, None));
        assert_eq!(done.skipped[0].1, "changed since it was read");

        let found = plan(&[file(&chat, How::History)], &held, &finder);
        let reader = File::open(&chat).unwrap();
        let done = apply(&found.changes, &backups).unwrap();
        drop(reader);
        assert_eq!(done.skipped[0].1, OPEN);
        assert!(fs::read_to_string(&chat).unwrap().contains(&password));
    }

    #[test]
    fn a_folder_of_somebody_else_reaches_no_other_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("theirs");
        fs::create_dir(&folder).unwrap();
        let other = dir.path().join("notes.txt");
        fs::write(&other, "mine\n").unwrap();
        fs::write(folder.join("0"), "theirs\n").unwrap();
        let list = |copy: &str| {
            let copies = serde_json::json!([{ "file": other, "copy": copy }]);
            fs::write(folder.join(MANIFEST), copies.to_string()).unwrap();
        };
        for copy in ["../notes.txt", "..", "", "./0"] {
            list(copy);
            assert!(Backup::open(&folder).is_err(), "{copy}");
        }
        // Any file can be named, but only one that is the starred copy is written.
        list("0");
        let restored = Backup::open(&folder).unwrap().restore().unwrap();
        assert_eq!(restored.skipped.len(), 1);
        assert_eq!(fs::read_to_string(&other).unwrap(), "mine\n");
    }

    #[test]
    fn short_values_come_out_as_words_and_broken_json_stays() {
        let finder = Finder::new(["Ab12Cd34"]).unwrap();
        let places = finder.places(b"pw: Ab12Cd34; hashAb12Cd34ef");
        assert_eq!(places, std::slice::from_ref(&(4..12)));

        let dir = tempfile::tempdir().unwrap();
        let chat = dir.path().join("chat.jsonl");
        fs::write(&chat, "{\"pin\": 48151623}\n").unwrap();
        let finder = Finder::new(["48151623"]).unwrap();
        let held = HashSet::from([chat.clone()]);
        let found = plan(&[file(&chat, How::History)], &held, &finder);
        assert_eq!(found.changes.len(), 0);
        assert!(found.kept[0].1.contains("JSON"));
    }
}
