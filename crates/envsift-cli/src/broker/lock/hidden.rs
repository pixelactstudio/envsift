//! The env files that a lock hides, and their copies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use envsift_core::envfiles::environment_of;
use zeroize::Zeroizing;

use super::copy::without_secrets;
use super::find::{Identity, holds_values, identity, mounts, other_paths};
use super::namespace::Cover;
use crate::broker::policy::{Allow, Policy};
use crate::broker::values::DEFAULT_ENV;

/// A larger file is no env file, and shows up empty.
const MAX_COPIED: u64 = 1024 * 1024;

#[derive(Debug)]
struct HiddenFile {
    copy: PathBuf,
    /// The file that is covered. Another one at the same path is not.
    identity: Identity,
    /// Every path that leads to it.
    paths: Vec<PathBuf>,
}

/// See the [module docs](self).
#[derive(Debug)]
pub struct Hidden {
    project: PathBuf,
    /// Files outside the project that a link in it led to when the lock started.
    linked: BTreeSet<PathBuf>,
    /// Folder of the copies.
    copies: PathBuf,
    /// Decides whose configuration stays readable: the environments agents may use anyway.
    policy: Policy,
    files: Mutex<BTreeMap<PathBuf, HiddenFile>>,
}

impl Hidden {
    pub fn new(project: &Path, linked: BTreeSet<PathBuf>, copies: PathBuf, policy: Policy) -> Self {
        Self {
            project: project.to_path_buf(),
            linked,
            copies,
            policy,
            files: Mutex::default(),
        }
    }

    fn files(&self) -> MutexGuard<'_, BTreeMap<PathBuf, HiddenFile>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the copy of an env file, or brings it up to date. Returns what has to be covered:
    /// nothing when the lock covers this file already.
    pub fn add(&self, path: &Path) -> io::Result<Vec<Cover>> {
        let found = match fs::metadata(path) {
            Ok(found) if found.is_file() => found,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => return Ok(Vec::new()),
        };
        let text = if found.len() <= MAX_COPIED {
            self.shown(path)
        } else {
            String::new()
        };
        let mut files = self.files();
        let known = files.get(path);
        let copy = known.map_or_else(
            || self.copies.join(files.len().to_string()),
            |known| known.copy.clone(),
        );
        // Only when it changed: a dev server that watches the file restarts on every write. In
        // place, because what is mounted is this file and not its path.
        if fs::read(&copy).ok().as_deref() != Some(text.as_bytes()) {
            fs::write(&copy, text)?;
        }
        let identity = identity(&found);
        if known.is_some_and(|known| known.identity == identity) {
            return Ok(Vec::new());
        }
        let mut paths = vec![path.to_path_buf()];
        paths.extend(other_paths(&mounts(), path));
        let hidden = HiddenFile {
            copy,
            identity,
            paths,
        };
        let covers = hidden.covers();
        files.insert(path.to_path_buf(), hidden);
        Ok(covers)
    }

    /// Lets the next [`Hidden::add`] cover the file again.
    pub fn forget(&self, path: &Path) {
        if let Some(file) = self.files().get_mut(path) {
            file.identity = (0, 0);
        }
    }

    /// What the inside sees of a file.
    fn shown(&self, path: &Path) -> String {
        let name = path.file_name().unwrap_or_default();
        // A file that only a script names can have any format.
        if !holds_values(name) {
            return String::new();
        }
        let Ok(bytes) = fs::read(path).map(Zeroizing::new) else {
            return String::new();
        };
        let environment = environment_of(&name.to_string_lossy());
        let environment = match environment.as_str() {
            "default" | "local" => DEFAULT_ENV,
            other => other,
        };
        let show_config =
            path.starts_with(&self.project) && self.policy.allow(environment) == Allow::Auto;
        without_secrets(&String::from_utf8_lossy(&bytes), show_config)
    }

    /// Whether the project may use a file, by the path that it has now. A program in the lock can
    /// make links and move whole folders, so a file of another project stays one wherever it is.
    pub fn is_ours(&self, path: &Path, file: Identity) -> bool {
        let is_here = |path: &Path| path.starts_with(&self.project) || self.linked.contains(path);
        let files = self.files();
        let mut known = files.iter().filter(|(_, hidden)| hidden.identity == file);
        is_here(path) && known.all(|(path, _)| is_here(path))
    }

    /// Whether every name of a file is hidden. `names` is how many it has.
    pub fn covers_all(&self, file: Identity, names: u64) -> bool {
        let files = self.files();
        let hidden = files.values().filter(|hidden| hidden.identity == file);
        hidden.count() as u64 >= names
    }

    /// Everything to cover in a new lock.
    pub fn covers(&self) -> Vec<Cover> {
        self.files().values().flat_map(HiddenFile::covers).collect()
    }

    /// Every hidden path with the identity of the file that is there outside, right now.
    pub fn real(&self) -> Vec<(PathBuf, Identity)> {
        let files = self.files();
        let paths = files.values().flat_map(|file| &file.paths);
        paths
            .filter_map(|path| Some((path.clone(), identity(&fs::metadata(path).ok()?))))
            .collect()
    }

    /// How many files are hidden in the project, and elsewhere.
    pub fn count(&self) -> (usize, usize) {
        let files = self.files();
        let here = files
            .keys()
            .filter(|path| path.starts_with(&self.project))
            .count();
        (here, files.len() - here)
    }
}

impl HiddenFile {
    fn covers(&self) -> Vec<Cover> {
        let paths = self.paths.iter().cloned();
        paths.map(|path| (self.copy.clone(), path)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_a_file_again_when_it_was_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let project = fs::canonicalize(dir.path()).unwrap();
        let copies = project.join("copies");
        fs::create_dir(&copies).unwrap();
        let hidden = Hidden::new(&project, BTreeSet::new(), copies.clone(), Policy::default());
        let env = project.join(".env");
        assert_eq!(hidden.add(&env).unwrap(), Vec::<Cover>::new());

        fs::write(&env, "PORT=3000\nAPI_TOKEN=8f3kd92mfk20dkf93kd0\n").unwrap();
        let covers = hidden.add(&env).unwrap();
        assert_eq!(covers[0], (copies.join("0"), env.clone()));
        let copy = || fs::read_to_string(copies.join("0")).unwrap();
        assert!(copy().starts_with("PORT=3000\nAPI_TOKEN=hidden-by-envsift\n"));

        // Another look does not touch the copy: programs inside may watch it.
        let old = std::time::SystemTime::UNIX_EPOCH;
        let written = || fs::metadata(copies.join("0")).unwrap().modified().unwrap();
        let open = fs::File::options().write(true).open(copies.join("0"));
        open.unwrap().set_modified(old).unwrap();
        assert_eq!(hidden.add(&env).unwrap(), Vec::<Cover>::new());
        assert_eq!(written(), old);

        // An edit in place only changes the copy.
        fs::write(&env, "PORT=4000\n").unwrap();
        assert_eq!(hidden.add(&env).unwrap(), Vec::<Cover>::new());
        assert!(copy().starts_with("PORT=4000\n"));
        // Most editors write another file and move it over the old one.
        fs::write(project.join("new"), "PORT=5000\n").unwrap();
        fs::rename(project.join("new"), &env).unwrap();
        assert_eq!(hidden.add(&env).unwrap(), covers);
        assert!(copy().starts_with("PORT=5000\n"));
        assert_eq!(hidden.count(), (1, 0));
    }

    #[test]
    fn a_file_of_another_project_stays_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for folder in ["copies", "project", "other", "shared"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        let write = |path: &str| {
            fs::write(root.join(path), "API_TOKEN=1\n").unwrap();
            root.join(path)
        };
        let (own, other, shared) = (
            write("project/.env"),
            write("other/.env"),
            write("shared/.env"),
        );
        let hidden = Hidden::new(
            &root.join("project"),
            BTreeSet::from([shared.clone()]),
            root.join("copies"),
            Policy::default(),
        );
        for path in [&own, &other, &shared] {
            hidden.add(path).unwrap();
        }
        let is_ours = |path: &Path| {
            let file = identity(&fs::metadata(path).unwrap());
            hidden.is_ours(path, file)
        };
        assert!(is_ours(&own) && is_ours(&shared));
        assert!(!is_ours(&other));
        // Moved in, and found there.
        fs::rename(root.join("other"), root.join("project/moved")).unwrap();
        let moved = root.join("project/moved/.env");
        assert!(!is_ours(&moved));
        hidden.add(&moved).unwrap();
        assert!(!is_ours(&moved));
        // The project can have new files.
        assert!(is_ours(&write("project/.env.local")));

        let file = |path: &Path| identity(&fs::metadata(path).unwrap());
        assert!(hidden.covers_all(file(&own), 1));
        assert!(!hidden.covers_all(file(&own), 2));
    }

    #[test]
    fn configuration_of_protected_environments_is_hidden_too() {
        let dir = tempfile::tempdir().unwrap();
        let copies = dir.path().join("copies");
        fs::create_dir(&copies).unwrap();
        let project = dir.path().join("project");
        fs::create_dir(&project).unwrap();
        let hidden = Hidden::new(&project, BTreeSet::new(), copies.clone(), Policy::default());
        for path in [
            project.join(".env.production"),
            dir.path().join(".env"),
            project.join("compose.vars"),
        ] {
            fs::write(&path, "PORT=3000\n").unwrap();
            let covers = hidden.add(&path).unwrap();
            let shown = fs::read_to_string(&covers[0].0).unwrap();
            assert!(!shown.contains("3000"), "{}: {shown}", path.display());
        }
    }
}
