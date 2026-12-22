//! What the lock hides: env files, and folders and sockets that lead to their values.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use directories::BaseDirs;
use envsift_core::envfiles::{environment_of, is_env_file_name};
use envsift_core::workspace::Workspace;
use ignore::{DirEntry, WalkBuilder, WalkState};

/// Folders that are large and hold what can be downloaded or built again. Build folders with a
/// copy of the env files in them, such as `.next/standalone`, are not among them.
const SKIPPED: &[&str] = &[
    ".cache",
    ".cargo",
    ".git",
    ".npm",
    ".pnpm-store",
    ".rustup",
    "__pycache__",
    "node_modules",
    "target",
];
/// How many folders deep the home folder is searched for the env files of other projects.
const HOME_DEPTH: usize = 9;
/// The same for folders elsewhere that the project has a link to.
const LINKED_DEPTH: usize = 5;

/// Folders below the home folder with old versions of edited files, env files too.
const EDITOR_COPIES: &[&str] = &[
    ".config/Code/User/History",
    ".config/Code - Insiders/User/History",
    ".config/VSCodium/User/History",
    ".config/Cursor/User/History",
    ".config/Windsurf/User/History",
    ".local/state/nvim",
    ".vim/undo",
    ".vim/swap",
    ".vim/backup",
];

/// Identifies a file whatever its path: the device and the inode.
pub type Identity = (u64, u64);

/// See [`Identity`].
pub fn identity(file: &Metadata) -> Identity {
    (file.dev(), file.ino())
}

/// Whether a file with this name holds values: an env file that is not a template, or the copy
/// that an editor makes of one (`.env~`, `#.env#`, `.#.env`).
pub fn holds_values(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let name = name.trim_start_matches(".#").trim_matches(['#', '~']);
    is_env_file_name(name) && environment_of(name) != "example"
}

/// Env files below a folder.
#[derive(Debug, Default)]
pub struct EnvFiles {
    /// Real paths of the files with values.
    pub files: BTreeSet<PathBuf>,
    /// Folders where env files are or may appear: the ones with an env file or a template.
    pub folders: BTreeSet<PathBuf>,
}

impl EnvFiles {
    /// Every env file of the project. That includes files that only a script or a compose file
    /// names, and what links lead to.
    pub fn of_project(project: &Path) -> Self {
        // Without a project the home folder or more would be searched all the way down.
        let home = BaseDirs::new().map(|base| base.home_dir().to_path_buf());
        if let Some(home) = home.filter(|home| home.starts_with(project)) {
            return Self::of_home(&home);
        }
        let (mut found, links) = Self::below(project, None);
        for target in links.iter().filter_map(|link| fs::canonicalize(link).ok()) {
            if target.is_file() {
                found.add(
                    target
                        .file_name()
                        .is_some_and(holds_values)
                        .then_some(target),
                );
            } else if !target.starts_with(project) && !project.starts_with(&target) {
                let (linked, _) = Self::below(&target, Some(LINKED_DEPTH));
                found.files.extend(linked.files);
                found.folders.extend(linked.folders);
            }
        }
        found.folders.insert(project.to_path_buf());
        if let Ok(workspace) = Workspace::discover(project) {
            for app in &workspace.apps {
                found.folders.insert(workspace.root.join(&app.dir));
            }
            let named = workspace.env_files.iter().filter(|file| !file.is_example());
            found.add(named.map(|file| workspace.root.join(&file.path)));
        }
        found
    }

    /// Env files of other projects in the home folder.
    pub fn of_home(home: &Path) -> Self {
        Self::below(home, Some(HOME_DEPTH)).0
    }

    fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let paths = paths.into_iter();
        self.files
            .extend(paths.filter_map(|path| fs::canonicalize(path).ok()));
    }

    /// Also returns every other link there is.
    fn below(folder: &Path, depth: Option<usize>) -> (Self, Vec<PathBuf>) {
        let found = search(folder, depth, |entry| {
            let name = entry.file_name();
            let is_link = entry.path_is_symlink();
            is_link || name.to_str().is_some_and(is_env_file_name) || holds_values(name)
        });
        let (paths, links): (Vec<PathBuf>, Vec<PathBuf>) = found.into_iter().partition(|path| {
            let name = path.file_name().unwrap_or_default();
            name.to_str().is_some_and(is_env_file_name) || holds_values(name)
        });

        let mut found = Self::default();
        let folders = paths.iter().filter_map(|path| path.parent());
        found.folders.extend(folders.map(Path::to_path_buf));
        let with_values = paths
            .into_iter()
            .filter(|path| path.file_name().is_some_and(holds_values));
        found.add(with_values);
        (found, links)
    }
}

/// Everything below a folder that is no folder and that `wanted` picks.
fn search(
    folder: &Path,
    depth: Option<usize>,
    wanted: impl Fn(&DirEntry) -> bool + Sync,
) -> Vec<PathBuf> {
    let mut walk = WalkBuilder::new(folder);
    walk.standard_filters(false)
        .max_depth(depth)
        .filter_entry(|entry| {
            let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
            let name = entry.file_name().to_str().unwrap_or_default();
            entry.depth() == 0 || !is_folder || !SKIPPED.contains(&name)
        });
    let (sender, paths) = mpsc::channel();
    let wanted = &wanted;
    walk.build_parallel().run(|| {
        let sender = sender.clone();
        Box::new(move |entry| {
            if let Ok(entry) = entry {
                let is_folder = entry.file_type().is_none_or(|kind| kind.is_dir());
                if !is_folder && wanted(&entry) {
                    let _sent = sender.send(entry.into_path());
                }
            }
            WalkState::Continue
        })
    });
    drop(sender);
    paths.into_iter().collect()
}

/// Other names of the same files.
#[derive(Debug, Default)]
pub struct HardLinks {
    /// The ones found.
    pub found: BTreeSet<PathBuf>,
    /// Files with one more name that is somewhere else.
    pub incomplete: Vec<PathBuf>,
}

/// Finds hard links to `files` in the project and the home folder.
pub fn hard_links(files: &BTreeSet<PathBuf>, project: &Path, home: &Path) -> HardLinks {
    let mut linked: HashMap<Identity, (u64, BTreeSet<PathBuf>)> = HashMap::new();
    for file in files {
        if let Ok(found) = fs::metadata(file) {
            let (_, names) = linked
                .entry(identity(&found))
                .or_insert_with(|| (found.nlink(), BTreeSet::new()));
            names.insert(file.clone());
        }
    }
    linked.retain(|_, (count, _)| *count > 1);
    let mut links = HardLinks::default();
    if linked.is_empty() {
        return links;
    }
    let is_linked = |entry: &DirEntry| {
        let found = entry.metadata().map(|found| identity(&found));
        found.is_ok_and(|found| linked.contains_key(&found))
    };
    let mut found = search(project, None, is_linked);
    found.extend(search(home, Some(HOME_DEPTH), is_linked));
    for path in found.iter().filter_map(|path| fs::canonicalize(path).ok()) {
        let own = fs::metadata(&path).map(|found| identity(&found));
        if let Some((_, names)) = own.ok().and_then(|own| linked.get_mut(&own)) {
            names.insert(path);
        }
    }
    for (count, names) in linked.into_values() {
        if (names.len() as u64) < count {
            links.incomplete.extend(names.first().cloned());
        }
        links.found.extend(names);
    }
    links.incomplete.sort();
    links
}

/// Existing folders of this person with old versions of env files.
pub fn editor_copies(home: &Path) -> Vec<PathBuf> {
    let folders = EDITOR_COPIES.iter().map(|folder| home.join(folder));
    folders.filter(|folder| folder.is_dir()).collect()
}

/// Folders with sockets of programs that run commands for whoever asks: the service manager and
/// the desktop (`/run/user/1000`), terminal multiplexers and X11, which passes on key presses.
/// What they start runs outside the lock.
pub fn socket_folders(runtime: Option<PathBuf>, user: u32) -> Vec<PathBuf> {
    let mut folders = vec![
        PathBuf::from(format!("/run/user/{user}")),
        PathBuf::from(format!("/tmp/tmux-{user}")),
        PathBuf::from("/tmp/.X11-unix"),
        PathBuf::from("/tmp/.ICE-unix"),
        PathBuf::from("/run/screen"),
    ];
    folders.extend(runtime);
    folders.sort();
    folders.dedup();
    folders.retain(|folder| folder.is_dir());
    folders
}

/// Sockets of container and machine managers. Whoever may start a container can read every file.
pub fn container_sockets(home: &Path, docker_host: Option<&str>) -> Vec<PathBuf> {
    let mut sockets: Vec<PathBuf> = [
        "/run/docker.sock",
        "/run/podman/podman.sock",
        "/run/containerd/containerd.sock",
        "/run/libvirt/libvirt-sock",
        "/run/incus/unix.socket",
        "/var/lib/incus/unix.socket",
        "/var/lib/lxd/unix.socket",
        "/var/snap/lxd/common/lxd/unix.socket",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    for socket in [
        ".docker/run/docker.sock",
        ".docker/desktop/docker.sock",
        ".colima/default/docker.sock",
        ".orbstack/run/docker.sock",
        ".rd/docker.sock",
    ] {
        sockets.push(home.join(socket));
    }
    sockets.extend(
        docker_host
            .and_then(|host| host.strip_prefix("unix://"))
            .map(PathBuf::from),
    );
    let mut real: Vec<PathBuf> = sockets
        .iter()
        .filter_map(|socket| fs::canonicalize(socket).ok())
        .collect();
    real.sort();
    real.dedup();
    real
}

/// One line of `/proc/self/mountinfo`: which part of a file system is where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    device: String,
    /// The folder of the file system that is mounted.
    root: PathBuf,
    /// Where it is mounted.
    at: PathBuf,
}

/// Every mount this process sees.
pub fn mounts() -> Vec<Mount> {
    let table = fs::read("/proc/self/mountinfo").unwrap_or_default();
    parse_mounts(&table)
}

fn parse_mounts(table: &[u8]) -> Vec<Mount> {
    table
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|byte| *byte == b' ').skip(2);
            Some(Mount {
                device: String::from_utf8_lossy(fields.next()?).into_owned(),
                root: unescaped(fields.next()?),
                at: unescaped(fields.next()?),
            })
        })
        .collect()
}

/// The kernel writes spaces, tabs, line breaks and backslashes as `\040`.
fn unescaped(field: &[u8]) -> PathBuf {
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((first, after)) = rest.split_first() {
        let code = after
            .get(..3)
            .filter(|_| *first == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        bytes.push(code.unwrap_or(*first));
        rest = if code.is_some() { &after[3..] } else { after };
    }
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

/// Other paths to the same file or folder, when its file system is mounted more than once.
/// Hiding one path does not hide the others.
pub fn other_paths(mounts: &[Mount], path: &Path) -> Vec<PathBuf> {
    let Ok(own) = fs::metadata(path).map(|file| identity(&file)) else {
        return Vec::new();
    };
    let mut others = candidates(mounts, path);
    others.retain(|other| fs::metadata(other).is_ok_and(|file| identity(&file) == own));
    others
}

fn candidates(mounts: &[Mount], path: &Path) -> Vec<PathBuf> {
    // The longest match holds the path; of two mounts in one place, the later one.
    let holds = |mount: &&Mount| path.starts_with(&mount.at);
    let depth = |mount: &&Mount| mount.at.components().count();
    let Some(own) = mounts.iter().filter(holds).max_by_key(depth) else {
        return Vec::new();
    };
    let Ok(below) = path.strip_prefix(&own.at) else {
        return Vec::new();
    };
    let in_file_system = joined(&own.root, below);
    let same_device = mounts.iter().filter(|mount| mount.device == own.device);
    let mut paths: Vec<PathBuf> = same_device
        .filter_map(|mount| {
            let below = in_file_system.strip_prefix(&mount.root).ok()?;
            Some(joined(&mount.at, below))
        })
        .filter(|other| other != path)
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Like `join`, without a slash at the end when there is nothing to add.
fn joined(folder: &Path, below: &Path) -> PathBuf {
    if below.as_os_str().is_empty() {
        folder.to_path_buf()
    } else {
        folder.join(below)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_files_with_values() {
        let holds = |name: &str| holds_values(OsStr::new(name));
        for name in [
            ".env",
            ".env.local",
            ".env.production",
            ".dev.vars",
            "prod.env",
            ".env~",
            "#.env#",
            ".#.env.local",
            ".env.swp",
        ] {
            assert!(holds(name), "{name}");
        }
        for name in [".env.example", ".env.local.sample", "README.md", "env.ts"] {
            assert!(!holds(name), "{name}");
        }
    }

    #[test]
    fn finds_env_files_in_build_output_and_behind_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        };
        write("repo/.env.example", "A=\n");
        write("repo/.next/standalone/.env", "A=1\n");
        write("repo/apps/web/.vercel/.env.development.local", "A=1\n");
        write("repo/node_modules/pkg/.env", "A=1\n");
        write(
            "repo/compose.yml",
            "services:\n  a:\n    env_file: ./a.vars\n",
        );
        write("repo/a.vars", "A=1\n");
        write("shared/secrets", "A=1\n");
        write("shared/conf/deep/.env", "A=1\n");
        write("other/.env.local", "A=1\n");
        for (target, link) in [
            ("../shared/secrets", "repo/.env"),
            ("../shared/conf", "repo/conf"),
            ("../other/.env.local", "repo/settings"),
            // Everything, and nothing.
            ("/", "repo/root"),
            ("gone", "repo/broken"),
        ] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }

        let found = EnvFiles::of_project(&root.join("repo"));
        let files: Vec<&Path> = found
            .files
            .iter()
            .map(|file| file.strip_prefix(&root).unwrap())
            .collect();
        let expected = [
            "other/.env.local",
            "repo/.next/standalone/.env",
            "repo/a.vars",
            "repo/apps/web/.vercel/.env.development.local",
            "shared/conf/deep/.env",
            "shared/secrets",
        ];
        assert_eq!(files, expected.map(Path::new));
        assert!(found.folders.contains(&root.join("repo")));
    }

    #[test]
    fn finds_other_names_of_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for folder in ["repo/node_modules", "home"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let (env, other) = (root.join("repo/.env"), root.join("repo/.env.local"));
        fs::write(&env, "A=1\n").unwrap();
        fs::write(&other, "A=1\n").unwrap();
        let files = BTreeSet::from([env.clone(), other.clone()]);
        let links = || hard_links(&files, &root.join("repo"), &root.join("home"));
        assert!(links().found.is_empty());

        let notes = root.join("home/notes.txt");
        fs::hard_link(&env, &notes).unwrap();
        assert_eq!(links().found, BTreeSet::from([notes, env.clone()]));
        assert_eq!(links().incomplete, Vec::<PathBuf>::new());
        // A place that is not searched.
        fs::hard_link(&other, root.join("repo/node_modules/copy")).unwrap();
        assert_eq!(links().incomplete, [other]);
    }

    #[test]
    fn follows_a_file_through_every_mount() {
        // The second line is a btrfs subvolume, the last one a folder mounted twice.
        let table = b"1 0 0:20 / / rw - btrfs /dev/a rw\n\
            2 1 0:21 /@home /home rw shared:1 - btrfs /dev/b rw\n\
            3 1 0:21 / /mnt/top\\040level rw - btrfs /dev/b rw\n\
            4 1 0:21 /@home/me/repo /srv/repo rw - btrfs /dev/b rw\n";
        let mounts = parse_mounts(table);
        assert_eq!(mounts[2].at, Path::new("/mnt/top level"));
        let others = candidates(&mounts, Path::new("/home/me/repo/.env"));
        let expected = ["/mnt/top level/@home/me/repo/.env", "/srv/repo/.env"];
        assert_eq!(others, expected.map(PathBuf::from));
        let others = candidates(&mounts, Path::new("/srv/repo"));
        let expected = ["/home/me/repo", "/mnt/top level/@home/me/repo"];
        assert_eq!(others, expected.map(PathBuf::from));
        assert_eq!(
            candidates(&mounts, Path::new("/etc/x")),
            Vec::<PathBuf>::new()
        );
    }
}
