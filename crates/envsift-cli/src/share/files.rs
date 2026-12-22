//! Reading user files and writing files that hold secrets.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::{Component, Path, PathBuf};

use envsift_core::envfiles::canonical;
use zeroize::Zeroizing;

use crate::commands::Context;
use crate::error::CliError;
use crate::ui::prompt;

/// Most links followed to find a file. The limit of Linux.
const MAX_LINKS: usize = 40;

/// Resolves a user path against the project root (`-C`). Absolute paths stay as they are.
pub fn resolve(ctx: &Context, path: &Path) -> PathBuf {
    ctx.root.join(path)
}

/// `path` as seen from the folder `root`, with `/` separators. A path that has nothing in common
/// with it stays as it is. Only the text counts, so both have to come from the same place: a folder
/// behind a link, or with a short name on Windows, has two paths. See [`shown`] and [`name_in`].
pub fn relative(root: &Path, path: &Path) -> String {
    between(root, path).unwrap_or_else(|| path.display().to_string())
}

/// The way from the folder `root` to `path`, `None` when they have nothing in common.
fn between(root: &Path, path: &Path) -> Option<String> {
    let (ups, inside) = root
        .ancestors()
        .enumerate()
        // The top of a disk is not worth a row of `../`.
        .filter(|(ups, folder)| *ups == 0 || folder.parent().is_some())
        .find_map(|(ups, folder)| Some((ups, path.strip_prefix(folder).ok()?)))?;
    let parts: Vec<String> = std::iter::repeat_n("..".to_owned(), ups)
        .chain(
            inside
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned()),
        )
        .collect();
    Some(parts.join("/"))
}

/// The name of `file` in the folder `root`, with `/` separators, or `None` when it is not in there.
/// It does not matter how a person wrote the two paths.
pub fn name_in(root: &Path, file: &Path) -> Option<String> {
    let (root, file) = (real_folder(root), real(file));
    is_inside(&root, &file).then(|| relative(&root, &file))
}

/// The one path of a file: links in its folder are resolved, but a link in its place stays, because
/// that is what git sees.
pub fn real(file: &Path) -> PathBuf {
    match file.file_name() {
        Some(name) => real_folder(folder_of(file)).join(name),
        None => real_folder(file),
    }
}

/// The one path of a folder, also when it does not exist yet.
fn real_folder(folder: &Path) -> PathBuf {
    match folder.file_name() {
        Some(name) if !folder.exists() => real_folder(folder_of(folder)).join(name),
        _ => canonical(folder),
    }
}

/// Whether `path` is in the folder `root` or below it.
fn is_inside(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|inside| {
        inside
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    })
}

/// Whether writing to `path` changes a file of the project in `root`. A repository can have links
/// that lead to other files of the person who cloned it, or into the folder of git.
pub fn is_in_project(root: &Path, path: &Path) -> bool {
    let target = follow_links(path);
    let (Ok(root), Ok(folder), Some(name)) = (
        root.canonicalize(),
        folder_of(&target).canonicalize(),
        target.file_name(),
    ) else {
        return false;
    };
    let is_git = |part: Component<'_>| part.as_os_str().eq_ignore_ascii_case(".git");
    let target = folder.join(name);
    let inside = target.strip_prefix(root);
    inside.is_ok_and(|inside| !inside.components().any(is_git))
}

/// Refuses to write through a link that leads out of the project in `root`: whoever made the
/// repository chose where it leads. Some people keep one env file elsewhere and link to it, so
/// with `can_ask` they can say that the link is theirs. Not for a path that a person typed.
pub fn check_link(root: &Path, file: &Path, can_ask: bool) -> Result<(), CliError> {
    if is_in_project(root, file) {
        return Ok(());
    }
    let real = file.canonicalize().unwrap_or_else(|_| follow_links(file));
    let leads = format!("{} leads to {}", shown(file), real.display());
    if !can_ask {
        return Err(
            CliError::failed("outside", format!("{leads}, outside of the project"))
                .why("a repository can have links to any file on this machine")
                .next_step(
                    "if the link is yours, run this in a terminal without `--yes`, or name the \
                     file to write",
                ),
        );
    }
    let question = format!("{leads}, outside of the project. Did you make that link?");
    if prompt::confirm(&question, false)? {
        Ok(())
    } else {
        Err(CliError::failed("cancelled", "nothing was written"))
    }
}

/// A path as people see it: relative to the folder the command runs in.
pub fn shown(path: &Path) -> String {
    let path = path.strip_prefix(".").unwrap_or(path);
    if path.is_relative() {
        return relative(Path::new(""), path);
    }
    seen_from(&std::env::current_dir().unwrap_or_default(), path)
}

/// An absolute path as seen from the folder `here`, however the two are written.
fn seen_from(here: &Path, path: &Path) -> String {
    between(&real_folder(here), &real(path)).unwrap_or_else(|| path.display().to_string())
}

/// Writes a file that holds secrets. Only the owner can read it (0600 on Unix), also when the
/// existing file was open to more people.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    replace(path, bytes, true).map_err(|error| writing(path, error))
}

/// Writes a file without secrets, such as `.gitignore`. An existing file keeps its mode.
pub fn write_public(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    replace(path, bytes, false).map_err(|error| writing(path, error))
}

fn writing(path: &Path, error: io::Error) -> CliError {
    CliError::io(format!("writing {}", shown(path)), error)
}

/// Replaces the content of a file in one step, so that a full disk, a crash or Ctrl-C leaves
/// either the old content or the new one. A link stays a link: the file behind it is replaced.
fn replace(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    let existing = fs::metadata(path).ok();
    if existing.as_ref().is_some_and(|found| !found.is_file()) {
        // A terminal or a pipe has no content to lose. A folder is an error.
        return OpenOptions::new().write(true).open(path)?.write_all(bytes);
    }
    let target = follow_links(path);
    let folder = folder_of(&target);
    fs::create_dir_all(folder)?;
    match rename_over(&target, folder, existing.as_ref(), bytes, private) {
        Err(error) if existing.is_some() && forbids_renaming(&error) => {
            overwrite(&target, bytes, private)
        }
        result => result,
    }
}

/// The file that a chain of links leads to, also when it does not exist yet.
fn follow_links(path: &Path) -> PathBuf {
    let mut target = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let Ok(link) = fs::read_link(&target) else {
            break;
        };
        target = target.parent().unwrap_or(Path::new("")).join(link);
    }
    target
}

/// The folder a file is in, `.` for a bare name.
pub fn folder_of(file: &Path) -> &Path {
    let folder = file.parent();
    let folder = folder.filter(|folder| !folder.as_os_str().is_empty());
    folder.unwrap_or(Path::new("."))
}

/// Writes a new file next to `target` and moves it over `target`. Its name starts with the name
/// of the target, so that ignore patterns such as `.env*` cover it.
fn rename_over(
    target: &Path,
    folder: &Path,
    existing: Option<&Metadata>,
    bytes: &[u8],
    private: bool,
) -> io::Result<()> {
    let mut prefix = target.file_name().unwrap_or_default().to_os_string();
    prefix.push(".");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(".tmp");
    #[cfg(unix)]
    if !private {
        // Without this the file is private. The umask still applies.
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut file = builder.tempfile_in(folder)?;
    file.as_file_mut().write_all(bytes)?;
    if let Some(existing) = existing {
        if !can_stand_in(file.as_file(), existing) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !private {
            file.as_file().set_permissions(existing.permissions())?;
        }
    }
    file.as_file().sync_all()?;
    file.persist(target).map_err(|error| error.error)?;
    Ok(())
}

/// Whether a new file can take the place of `existing` for everybody who uses it: no hard link
/// would keep the old content, and the owner stays the same, also under `sudo`.
fn can_stand_in(file: &File, existing: &Metadata) -> bool {
    #[cfg(unix)]
    {
        let owner = (existing.uid(), existing.gid());
        let same = file
            .metadata()
            .is_ok_and(|new| (new.uid(), new.gid()) == owner);
        existing.nlink() == 1 && (same || fchown(file, Some(owner.0), Some(owner.1)).is_ok())
    }
    #[cfg(not(unix))]
    {
        let _unused = (file, existing);
        true
    }
}

/// Whether the error says that nothing can be created next to the file or moved over it. The
/// file itself may still be writable then: in a read-only folder, or mounted into a container.
fn forbids_renaming(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
            | io::ErrorKind::ResourceBusy
            | io::ErrorKind::CrossesDevices
    )
}

/// Writes into the file itself. A private copy of the old content exists until that is done; when
/// the write fails, the old content is put back.
fn overwrite(target: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(target)?;
    let mut old = Zeroizing::new(Vec::new());
    file.read_to_end(&mut old)?;
    let mut copy = tempfile::Builder::new()
        .prefix("envsift-backup-")
        .tempfile()?;
    copy.as_file_mut().write_all(&old)?;
    copy.as_file().sync_all()?;
    #[cfg(unix)]
    if private {
        // Only works for the owner, and nobody else can do more.
        let _mode = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _unused = private;

    let Err(error) = fill(&mut file, bytes) else {
        return Ok(());
    };
    if fill(&mut file, &old).is_ok() {
        return Err(error);
    }
    let (_, copy) = copy.keep().map_err(|error| error.error)?;
    Err(io::Error::new(
        error.kind(),
        format!("{error}; the old content is in {}", copy.display()),
    ))
}

/// Makes `bytes` the whole content of an open file. The file only gets shorter at the end, so
/// there is always room to put the old content back.
fn fill(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    file.rewind()?;
    file.write_all(bytes)?;
    let end = file.stream_position()?;
    file.set_len(end)?;
    file.sync_all()
}

/// Reads a text file, or returns `None` when it does not exist.
pub fn read_optional(path: &Path) -> Result<Option<String>, CliError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CliError::io(format!("reading {}", path.display()), error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn names_files_relative_to_the_project() {
        let root = Path::new("project");
        assert_eq!(relative(root, &root.join("apps").join(".env")), "apps/.env");
        assert_eq!(relative(Path::new("."), Path::new("./.env")), ".env");
        assert_eq!(relative(root, Path::new("other/.env")), "other/.env");
        let app = Path::new("/work/shop/apps/web");
        assert_eq!(relative(app, Path::new("/work/shop/.env")), "../../.env");
        assert_eq!(relative(app, app), "");
        assert_eq!(relative(app, Path::new("/tmp/.env")), "/tmp/.env");
        assert!(is_inside(Path::new("."), Path::new("./.env")));
        assert!(!is_inside(Path::new("."), Path::new("./../other/.env")));
    }

    /// A folder on Windows can also have two paths: `RUNNER~1` and `runneradmin` are the same one.
    #[cfg(unix)]
    #[test]
    fn a_folder_with_two_paths_is_one_folder() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("deep").join("project");
        fs::create_dir_all(project.join("app")).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&project, &link).unwrap();
        for (here, there) in [(&project, &link), (&link, &project), (&link, &link)] {
            assert_eq!(seen_from(here, &there.join(".env")), ".env");
            assert_eq!(seen_from(&here.join("app"), &there.join(".env")), "../.env");
            let name = |file: &str| name_in(here, &there.join(file));
            assert_eq!(name(".env").unwrap(), ".env");
            assert_eq!(name("app/../new/dir/.env").unwrap(), "new/dir/.env");
            assert_eq!(name("../.env"), None);
        }
        // Git sees the link, not the file behind it.
        fs::write(dir.path().join("values"), "A=1\n").unwrap();
        std::os::unix::fs::symlink("../../values", project.join(".env")).unwrap();
        assert_eq!(name_in(&link, &project.join(".env")).unwrap(), ".env");
        assert_eq!(name_in(&link, &dir.path().join("values")), None);
    }

    #[test]
    fn writes_private_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(".env");
        write_private(&path, b"A=1\n").unwrap();
        #[cfg(unix)]
        {
            assert_eq!(mode(&path), 0o600);
            set_mode(&path, 0o644);
        }
        write_private(&path, b"B=2\n").unwrap();
        assert_eq!(read(&path), "B=2\n");
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);
        // No other file is left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(read_optional(&dir.path().join("missing")).unwrap(), None);
        assert!(write_private(dir.path(), b"A=1\n").is_err());
    }

    /// Windows does not move a file over one that is open, so there it is written in place.
    #[cfg(unix)]
    #[test]
    fn never_empties_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        fs::write(&path, "OLD=1\n").unwrap();
        // A program that opened the file before still reads all of it.
        let mut before = File::open(&path).unwrap();
        write_private(&path, b"NEW=1\n").unwrap();
        let mut text = String::new();
        before.read_to_string(&mut text).unwrap();
        assert_eq!(text, "OLD=1\n");
        assert_eq!(read(&path), "NEW=1\n");
    }

    #[test]
    fn overwrites_with_shorter_and_longer_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        fs::write(&path, "OLD=1\n").unwrap();
        for text in ["A=1\n", "A=1\nB=22222222\n", ""] {
            overwrite(&path, text.as_bytes(), true).unwrap();
            assert_eq!(read(&path), text);
        }
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn follows_links_to_the_real_file() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        fs::create_dir(&app).unwrap();
        let shared = dir.path().join("shared.env");
        fs::write(&shared, "OLD=1\n").unwrap();
        symlink("../shared.env", app.join("link")).unwrap();
        symlink("link", app.join(".env")).unwrap();
        write_private(&app.join(".env"), b"NEW=1\n").unwrap();
        assert!(app.join(".env").is_symlink());
        assert!(app.join("link").is_symlink());
        assert_eq!(read(&shared), "NEW=1\n");
        assert_eq!(mode(&shared), 0o600);

        // The file behind a link does not have to exist.
        fs::remove_file(&shared).unwrap();
        write_private(&app.join(".env"), b"AGAIN=1\n").unwrap();
        assert!(app.join(".env").is_symlink());
        assert_eq!(read(&shared), "AGAIN=1\n");
    }

    #[cfg(unix)]
    #[test]
    fn knows_which_links_lead_out_of_the_project() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir(dir.path().join("home")).unwrap();
        fs::write(dir.path().join("home/notes"), "").unwrap();
        for (name, target) in [
            ("own", "shared.env"),
            ("out", "../home/notes"),
            ("absent", "../home/new"),
            ("twice", "out"),
            ("hook", ".git/config"),
            ("folder", "../home"),
        ] {
            symlink(target, root.join(name)).unwrap();
        }
        for name in ["new", ".gitignore", "own"] {
            assert!(is_in_project(&root, &root.join(name)), "{name}");
        }
        let outside = [
            "out",
            "absent",
            "twice",
            "hook",
            "folder/new",
            "missing/new",
        ];
        for name in outside {
            assert!(!is_in_project(&root, &root.join(name)), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_stay_together() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        fs::write(&one, "OLD=1\n").unwrap();
        fs::hard_link(&one, &two).unwrap();
        write_private(&one, b"NEW=1\n").unwrap();
        assert_eq!(read(&two), "NEW=1\n");
    }

    #[cfg(unix)]
    #[test]
    fn writes_files_in_read_only_folders() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("mounted");
        let path = folder.join(".env");
        write_private(&path, b"OLD=1\n").unwrap();
        set_mode(&folder, 0o555);
        let written = write_private(&path, b"NEW=1\n");
        let created = write_private(&folder.join("other"), b"A=1\n");
        set_mode(&path, 0o444);
        let refused = write_private(&path, b"LOST=1\n");
        set_mode(&folder, 0o755);

        written.unwrap();
        // Root may write anywhere.
        if created.is_err() {
            refused.unwrap_err();
            assert_eq!(read(&path), "NEW=1\n");
        }
    }

    #[cfg(unix)]
    #[test]
    fn public_files_keep_their_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".gitignore");
        fs::write(&path, "one\n").unwrap();
        let usual = mode(&path);
        set_mode(&path, 0o640);
        write_public(&path, b"two\n").unwrap();
        assert_eq!((read(&path).as_str(), mode(&path)), ("two\n", 0o640));

        fs::remove_file(&path).unwrap();
        write_public(&path, b"three\n").unwrap();
        assert_eq!(mode(&path), usual);
    }
}
