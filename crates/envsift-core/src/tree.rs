//! The one walk over the files of a repository.
//!
//! Env files are looked for in every folder, because git ignores most of them. Code counts only
//! where no ignore file names it. One walk finds both, so ignore files are matched here instead of
//! in the `ignore` crate, which leaves out what they name. Reading the code comes after the walk:
//! see [`in_parallel`].

use std::collections::HashMap;
use std::fs;
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{DirEntry, Match, WalkBuilder, WalkState};

use crate::envfiles::{MAX_DEPTH, is_home_or_top, tracked_but_ignored};
use crate::scanner::{Language, SKIP_DIRS, ScanOptions, Unreadable, reason};

/// Like [`MAX_DEPTH`], for the home folder and the top of a disk, where a full walk would take
/// minutes.
const HOME_DEPTH: usize = 3;

/// More threads than this do not make reading faster.
const MAX_THREADS: usize = 12;

/// The code of a repository.
#[derive(Debug, Default)]
pub(crate) struct Code {
    /// Files that can read a variable, sorted. Relative to the root, with `/` separators.
    pub files: Vec<String>,
    /// Folders that could not be opened, sorted.
    pub unreadable: Vec<Unreadable>,
}

/// What [`walk_files`] calls for each file: with its path relative to the root, and the full one.
type Pick<'a, T> = &'a (dyn Fn(&str, &Path) -> Option<T> + Sync);

/// Walks the files below `root` without dependency, build and virtualenv folders, and collects
/// what `pick` returns. Links come up like files; linked folders are not entered.
pub(crate) fn walk_files<T: Send>(root: &Path, pick: Pick<'_, T>) -> Vec<T> {
    walk(root, Some(pick), None).0
}

/// Finds the code below `root`.
pub(crate) fn code_files(root: &Path, options: &ScanOptions) -> Code {
    walk::<()>(root, None, Some(options)).1
}

/// [`walk_files`] and [`code_files`] in one walk.
pub(crate) fn walk_all<T: Send>(
    root: &Path,
    pick: Pick<'_, T>,
    options: &ScanOptions,
) -> (Vec<T>, Code) {
    walk(root, Some(pick), Some(options))
}

fn walk<T: Send>(
    root: &Path,
    pick: Option<Pick<'_, T>>,
    options: Option<&ScanOptions>,
) -> (Vec<T>, Code) {
    let root = &std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let depth = if is_home_or_top(root) {
        HOME_DEPTH
    } else {
        MAX_DEPTH
    };
    let respect = options.is_some_and(|options| options.respect_gitignore);
    let folders = Folders::new(root, respect);
    let picked: Mutex<Vec<T>> = Mutex::default();
    let code: Mutex<Code> = Mutex::default();

    let enter = |entry: &DirEntry| {
        let is_ignored = folders.enter(entry.path());
        let is_near = pick.is_some() && entry.depth() <= depth;
        // `.env` as a folder is a Python virtualenv; `.envsift` holds encrypted team files.
        let is_env = entry.depth() > 0 && entry.file_name().to_string_lossy().starts_with(".env");
        if options.is_some() && !is_ignored || is_near && !is_env {
            WalkState::Continue
        } else {
            WalkState::Skip
        }
    };
    let visit = |entry: &DirEntry| {
        let full = entry.path();
        let Some(path) = relative_path(root, full) else {
            return;
        };
        let is_near = entry.depth() <= depth + 1 && !is_in_env_folder(&path);
        let found = pick.filter(|_| is_near);
        if let Some(found) = found.and_then(|pick| pick(&path, full)) {
            lock(&picked).push(found);
        }
        let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
        if options.is_some() && is_file && is_code(&path) && !folders.ignores(full) {
            lock(&code).files.push(path);
        }
    };
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .threads(options.map_or(0, |options| options.threads))
        .filter_entry(|entry| !is_skipped(entry));
    thread::scope(|scope| {
        // Git takes about as long as the walk, so it runs at the same time.
        let tracked = scope.spawn(|| respect.then(|| tracked_but_ignored(root)));
        builder.build_parallel().run(|| {
            Box::new(|entry| match entry {
                Ok(entry) if entry.file_type().is_some_and(|kind| kind.is_dir()) => enter(&entry),
                Ok(entry) => {
                    visit(&entry);
                    WalkState::Continue
                }
                Err(error) => {
                    let failed = options.and_then(|_| failed_folder(root, &error));
                    if let Some((path, reason)) = failed.filter(|(path, _)| !folders.is_out(path)) {
                        let file = relative_path(root, path).unwrap_or_else(|| ".".to_owned());
                        lock(&code).unreadable.push(Unreadable { file, reason });
                    }
                    WalkState::Continue
                }
            })
        });
        for path in tracked.join().ok().flatten().unwrap_or_default() {
            let is_file = fs::symlink_metadata(root.join(&path)).is_ok_and(|meta| meta.is_file());
            let is_skipped = path.split('/').any(|folder| SKIP_DIRS.contains(&folder));
            if is_file && !is_skipped && is_code(&path) {
                lock(&code).files.push(path);
            }
        }
    });

    let mut code = code.into_inner().unwrap_or_else(PoisonError::into_inner);
    code.files.sort_unstable();
    code.files.dedup();
    code.unreadable.sort();
    let picked = picked.into_inner();
    (picked.unwrap_or_else(PoisonError::into_inner), code)
}

fn lock<T>(collected: &Mutex<T>) -> MutexGuard<'_, T> {
    collected.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_skipped(entry: &DirEntry) -> bool {
    let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
    let name = entry.file_name().to_string_lossy();
    entry.depth() > 0 && is_folder && SKIP_DIRS.contains(&name.as_ref())
}

fn is_in_env_folder(path: &str) -> bool {
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    folder.starts_with(".env") || folder.contains("/.env")
}

/// The folder that could not be opened, and why.
fn failed_folder<'a>(root: &'a Path, error: &'a ignore::Error) -> Option<(&'a Path, String)> {
    let mut error = error;
    let mut path = root;
    loop {
        match error {
            ignore::Error::WithPath { path: at, err } => {
                path = at;
                error = err;
            }
            ignore::Error::WithDepth { err, .. } => error = err,
            ignore::Error::Io(error) => return Some((path, reason(error))),
            _ => return None,
        }
    }
}

/// What the ignore files say about the folders that the walk has entered.
struct Folders {
    /// `None` when ignore files do not count.
    seen: Option<RwLock<HashMap<PathBuf, Folder>>>,
    /// The ignore files above the root.
    above: Option<Arc<Rules>>,
}

#[derive(Clone)]
struct Folder {
    rules: Option<Arc<Rules>>,
    is_ignored: bool,
}

impl Folders {
    fn new(root: &Path, respect: bool) -> Self {
        let mut above = None;
        if respect {
            let folders: Vec<&Path> = root.ancestors().skip(1).collect();
            for folder in folders.into_iter().rev() {
                above = Rules::read(folder, above);
            }
        }
        Self {
            seen: respect.then(RwLock::default),
            above,
        }
    }

    /// Reads the ignore files of a folder. Comes before its files. Returns whether it is ignored.
    fn enter(&self, path: &Path) -> bool {
        let Some(seen) = &self.seen else {
            return false;
        };
        let parent = path.parent().and_then(|parent| self.get(parent));
        let is_root = parent.is_none();
        let above = parent.unwrap_or_else(|| Folder {
            rules: self.above.clone(),
            is_ignored: false,
        });
        let is_ignored = above.is_ignored || !is_root && above.ignores(path, true);
        let rules = if is_ignored {
            None
        } else {
            Rules::read(path, above.rules)
        };
        let folder = Folder { rules, is_ignored };
        let mut seen = seen.write().unwrap_or_else(PoisonError::into_inner);
        seen.insert(path.to_path_buf(), folder);
        is_ignored
    }

    fn get(&self, folder: &Path) -> Option<Folder> {
        let seen = self.seen.as_ref()?.read();
        let seen = seen.unwrap_or_else(PoisonError::into_inner);
        seen.get(folder).cloned()
    }

    /// Whether a file is ignored, by itself or with its folder.
    fn ignores(&self, path: &Path) -> bool {
        let folder = path.parent().and_then(|parent| self.get(parent));
        folder.is_some_and(|folder| folder.is_ignored || folder.ignores(path, false))
    }

    /// Whether a folder is ignored.
    fn is_out(&self, folder: &Path) -> bool {
        self.get(folder).is_some_and(|folder| folder.is_ignored)
    }
}

impl Folder {
    fn ignores(&self, path: &Path, is_dir: bool) -> bool {
        let rules = self.rules.as_ref();
        rules.is_some_and(|rules| rules.ignore(path, is_dir))
    }
}

/// The ignore files of one folder, and the closest ones above it.
struct Rules {
    above: Option<Arc<Rules>>,
    /// `.ignore`, which wins over the files of git.
    own: Option<Gitignore>,
    /// `.gitignore`
    git: Option<Gitignore>,
    /// `.git/info/exclude`
    exclude: Option<Gitignore>,
    /// Whether a repository starts here. The files of git above it do not count.
    is_repository: bool,
}

impl Rules {
    /// The rules in `folder`, or those above it when it has none.
    fn read(folder: &Path, above: Option<Arc<Self>>) -> Option<Arc<Self>> {
        let git_folder = git_folder(folder);
        let rules = Self {
            own: patterns(folder, &folder.join(".ignore")),
            git: patterns(folder, &folder.join(".gitignore")),
            exclude: git_folder
                .as_ref()
                .and_then(|git| patterns(folder, &git.join("info/exclude"))),
            is_repository: git_folder.is_some(),
            above,
        };
        let has_patterns = rules.own.is_some() || rules.git.is_some() || rules.exclude.is_some();
        if has_patterns || rules.is_repository {
            Some(Arc::new(rules))
        } else {
            rules.above
        }
    }

    /// Whether they name `path`. The closest file with something to say decides.
    fn ignore(&self, path: &Path, is_dir: bool) -> bool {
        let say = |patterns: &Option<Gitignore>| {
            let found = patterns.as_ref().map(|it| it.matched(path, is_dir));
            found.map_or(Match::None, |found| found.map(|_| ()))
        };
        let (mut git, mut exclude) = (Match::None, Match::None);
        let mut is_outside = false;
        let mut next = Some(self);
        while let Some(rules) = next {
            let own = say(&rules.own);
            if !own.is_none() {
                return own.is_ignore();
            }
            if !is_outside {
                if git.is_none() {
                    git = say(&rules.git);
                }
                if exclude.is_none() {
                    exclude = say(&rules.exclude);
                }
                is_outside = rules.is_repository;
            }
            next = rules.above.as_deref();
        }
        git.or(exclude).is_ignore()
    }
}

/// Where git keeps the files of the repository that starts in `folder`. In a worktree `.git` is a
/// file that says where to look.
fn git_folder(folder: &Path) -> Option<PathBuf> {
    let git = folder.join(".git");
    let kind = fs::metadata(&git).ok()?;
    if kind.is_dir() {
        return Some(git);
    }
    let read = |path: &Path| {
        let text = fs::read_to_string(path).ok()?;
        let place = text.trim().trim_start_matches("gitdir:").trim_start();
        Some(path.parent()?.join(place))
    };
    let own = read(&git).unwrap_or(git);
    Some(read(&own.join("commondir")).unwrap_or(own))
}

/// The patterns in an ignore file. `None` when it does not exist or has none.
fn patterns(folder: &Path, file: &Path) -> Option<Gitignore> {
    if !file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(folder);
    // It says which lines are no patterns. The others still count.
    let _ = builder.add(file);
    builder.build().ok().filter(|patterns| !patterns.is_empty())
}

/// Calls `work` for every path on several threads, or on `threads` when that is not 0, and
/// collects what it returns, in no order.
pub(crate) fn in_parallel<T: Send>(
    paths: &[String],
    threads: usize,
    work: impl Fn(&str) -> Option<T> + Sync,
) -> Vec<T> {
    let count = if threads == 0 {
        thread::available_parallelism().map_or(1, NonZero::get)
    } else {
        threads
    };
    let next = AtomicUsize::new(0);
    let run = || {
        let mut found = Vec::new();
        while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
            found.extend(work(path));
        }
        found
    };
    thread::scope(|scope| {
        let threads = 1..count.min(MAX_THREADS).min(paths.len());
        let others: Vec<_> = threads.map(|_| scope.spawn(run)).collect();
        let mut found = run();
        for other in others {
            match other.join() {
                Ok(more) => found.extend(more),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        found
    })
}

/// Files that can read a variable: what the scanner reads, and what starts or builds a project.
pub(crate) fn is_code(path: &str) -> bool {
    const NAMES: &[&str] = &[
        "Justfile",
        "Makefile",
        "Procfile",
        "justfile",
        "package.json",
    ];
    const EXTENSIONS: &[&str] = &[
        "cfg", "conf", "dart", "erb", "fish", "gradle", "hcl", "ini", "mk", "nix", "ps1", "scala",
        "sql", "swift", "tf", "toml", "tpl",
    ];
    let name = path.rsplit('/').next().unwrap_or(path);
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    Language::detect(path).is_some() || NAMES.contains(&name) || EXTENSIONS.contains(&extension)
}

/// `path` relative to `root`, with `/` separators.
pub(crate) fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository with a second one in it, inside a folder with ignore files of its own.
    const FILES: &[(&str, &str)] = &[
        // Git does not look above a repository.
        (".gitignore", "*.gen.js\nabove/\n"),
        (".ignore", "vetoed.js\n"),
        ("repo/.git/info/exclude", "private.js\n"),
        (
            "repo/.gitignore",
            "# note\nlogs/\n/only-here.js\n*.tmp.js\n!keep.tmp.js\n.env\ndata/*\n!data/kept\n",
        ),
        ("repo/.env", ""),
        ("repo/a.js", ""),
        ("repo/a.gen.js", ""),
        ("repo/vetoed.js", ""),
        ("repo/private.js", ""),
        ("repo/only-here.js", ""),
        ("repo/x.tmp.js", ""),
        ("repo/keep.tmp.js", ""),
        ("repo/notes.md", ""),
        ("repo/Makefile", ""),
        ("repo/above/b.js", ""),
        ("repo/logs/c.js", ""),
        ("repo/logs/.env.local", ""),
        ("repo/data/d.js", ""),
        ("repo/data/kept/e.js", ""),
        ("repo/node_modules/pkg/index.js", ""),
        ("repo/.env.d/f.js", ""),
        ("repo/.env.d/.env", ""),
        (
            "repo/sub/.gitignore",
            "!private.js\n!only-here.js\n*.js\n!h.js\n",
        ),
        ("repo/sub/g.js", ""),
        ("repo/sub/h.js", ""),
        ("repo/sub/private.js", ""),
        ("repo/sub/logs/i.js", ""),
        ("repo/sub/.ignore", "!g.js\n"),
        ("repo/module/.git/info/exclude", ""),
        ("repo/module/private.js", ""),
        ("repo/module/y.tmp.js", ""),
        ("repo/module/vetoed.js", ""),
        ("repo/1/2/3/4/5/6/7/8/9/10/deep.js", ""),
        ("repo/1/2/3/4/5/6/7/8/9/10/.env", ""),
    ];

    fn repository() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in FILES {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        let root = dir.path().join("repo");
        (dir, root)
    }

    /// What the walk of the `ignore` crate finds.
    fn walked_by_ignore(root: &Path) -> Vec<String> {
        let mut builder = WalkBuilder::new(root);
        builder
            .hidden(false)
            .git_global(false)
            .filter_entry(|entry| !is_skipped(entry));
        let files = builder.build().map(Result::unwrap);
        let files = files.filter(|entry| entry.file_type().unwrap().is_file());
        let paths = files.filter_map(|entry| relative_path(root, entry.path()));
        let mut paths: Vec<String> = paths.filter(|path| is_code(path)).collect();
        paths.sort();
        paths
    }

    #[test]
    fn ignore_files_mean_what_they_mean_to_the_ignore_crate() {
        let (_dir, root) = repository();
        let code = code_files(&root, &ScanOptions::default());
        assert_eq!(code.files, walked_by_ignore(&root));
        assert_eq!(code.unreadable, []);
        for (path, is_there) in [
            ("a.js", true),
            ("Makefile", true),
            ("keep.tmp.js", true),
            ("data/kept/e.js", true),
            ("sub/g.js", true),
            ("a.gen.js", true),
            ("above/b.js", true),
            ("module/private.js", true),
            ("1/2/3/4/5/6/7/8/9/10/deep.js", true),
            ("logs/c.js", false),
            ("private.js", false),
            ("vetoed.js", false),
            ("node_modules/pkg/index.js", false),
        ] {
            assert_eq!(code.files.iter().any(|it| it == path), is_there, "{path}");
        }
        let all = ScanOptions {
            respect_gitignore: false,
            ..ScanOptions::default()
        };
        let all = code_files(&root, &all).files;
        assert!(all.iter().any(|path| path == "logs/c.js"), "{all:?}");
    }

    #[test]
    fn ignore_files_mean_what_they_mean_to_git() {
        let (dir, root) = repository();
        // Git does not know these.
        for path in [".ignore", "repo/sub/.ignore"] {
            fs::remove_file(dir.path().join(path)).unwrap();
        }
        let git = |folder: &str, args: &[&str]| {
            let mut git = crate::git::command(&root.join(folder));
            // Not what the person ignores everywhere.
            git.args(["-c", "core.excludesFile="]).args(args);
            let output = git.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let folders = ["", "module/"];
        // Both first, so that each one only lists its own files.
        for folder in folders {
            git(folder, &["init", "-q"]);
        }
        let mut expected = Vec::new();
        for folder in folders {
            let files = git(folder, &["ls-files", "--others", "--exclude-standard"]);
            expected.extend(files.lines().map(|path| format!("{folder}{path}")));
        }
        expected.retain(|path| is_code(path) && !path.starts_with("node_modules/"));
        expected.sort();
        let code = code_files(&root, &ScanOptions::default());
        assert_eq!(code.files, expected);
    }

    #[test]
    fn a_worktree_shares_the_exclude_file() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        };
        write("repo/.git/info/exclude", "private.js\n");
        write("repo/.git/worktrees/copy/commondir", "../..\n");
        let own = dir.path().join("repo/.git/worktrees/copy");
        write("copy/.git", &format!("gitdir: {}\n", own.display()));
        write("copy/private.js", "");
        write("copy/a.js", "");
        let root = dir.path().join("copy");
        let code = code_files(&root, &ScanOptions::default());
        assert_eq!(code.files, ["a.js"]);
        assert_eq!(code.files, walked_by_ignore(&root));
    }

    #[test]
    fn env_files_are_found_where_git_does_not_look() {
        let (_dir, root) = repository();
        let is_env = |path: &str, _: &Path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name.starts_with(".env").then(|| path.to_owned())
        };
        let mut files = walk_files(&root, &is_env);
        files.sort();
        assert_eq!(files, [".env", "logs/.env.local"]);
        let (mut found, code) = walk_all(&root, &is_env, &ScanOptions::default());
        found.sort();
        assert_eq!(found, files);
        assert_eq!(code.files, walked_by_ignore(&root));
    }

    #[test]
    fn every_path_is_worked_on_once() {
        let paths: Vec<String> = (0..1000).map(|index| index.to_string()).collect();
        for threads in [0, 1, 3] {
            let mut found = in_parallel(&paths, threads, |path| path.parse::<usize>().ok());
            found.sort_unstable();
            assert!(found.into_iter().eq(0..1000), "{threads}");
        }
        let nothing = in_parallel(&[], 0, |path| Some(path.len()));
        assert_eq!(nothing, [0; 0]);
    }
}
