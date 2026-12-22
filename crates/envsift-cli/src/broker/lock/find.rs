//! What the lock hides: env files, and folders and sockets that lead to their values.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use directories::BaseDirs;
use envsift_core::envfiles::{environment_of, is_env_file_name};
use envsift_core::workspace::Workspace;
use ignore::{WalkBuilder, WalkState};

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
    /// names, and the targets of links.
    pub fn of_project(project: &Path) -> Self {
        // Without a project the home folder or more would be searched all the way down.
        let home = BaseDirs::new().map(|base| base.home_dir().to_path_buf());
        if let Some(home) = home.filter(|home| home.starts_with(project)) {
            return Self::of_home(&home);
        }
        let mut found = Self::below(project, None);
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
        Self::below(home, Some(HOME_DEPTH))
    }

    fn add(&mut self, paths: impl Iterator<Item = PathBuf>) {
        self.files
            .extend(paths.filter_map(|path| fs::canonicalize(path).ok()));
    }

    fn below(folder: &Path, depth: Option<usize>) -> Self {
        let mut walk = WalkBuilder::new(folder);
        walk.standard_filters(false)
            .max_depth(depth)
            .filter_entry(|entry| {
                let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
                let name = entry.file_name().to_str().unwrap_or_default();
                entry.depth() == 0 || !is_folder || !SKIPPED.contains(&name)
            });
        let (sender, paths) = mpsc::channel();
        walk.build_parallel().run(|| {
            let sender = sender.clone();
            Box::new(move |entry| {
                if let Ok(entry) = entry {
                    let is_folder = entry.file_type().is_none_or(|kind| kind.is_dir());
                    let name = entry.file_name();
                    let is_env_file = name.to_str().is_some_and(is_env_file_name);
                    if !is_folder && (is_env_file || holds_values(name)) {
                        let _sent = sender.send(entry.into_path());
                    }
                }
                WalkState::Continue
            })
        });
        drop(sender);

        let mut found = Self::default();
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        let folders = paths.iter().filter_map(|path| path.parent());
        found.folders.extend(folders.map(Path::to_path_buf));
        let with_values = paths
            .into_iter()
            .filter(|path| path.file_name().is_some_and(holds_values));
        found.add(with_values);
        found
    }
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
        std::os::unix::fs::symlink("../shared/secrets", root.join("repo/.env")).unwrap();

        let found = EnvFiles::of_project(&root.join("repo"));
        let files: Vec<&Path> = found
            .files
            .iter()
            .map(|file| file.strip_prefix(&root).unwrap())
            .collect();
        let expected = [
            "repo/.next/standalone/.env",
            "repo/a.vars",
            "repo/apps/web/.vercel/.env.development.local",
            "shared/secrets",
        ];
        assert_eq!(files, expected.map(Path::new));
        assert!(found.folders.contains(&root.join("repo")));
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
