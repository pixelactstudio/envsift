//! Reading user files and writing files that hold secrets.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::commands::Context;
use crate::error::CliError;

/// Resolves a user path against the project root (`-C`). Absolute paths stay as they are.
pub fn resolve(ctx: &Context, path: &Path) -> PathBuf {
    ctx.root.join(path)
}

/// Writes a file readable only by the owner (0600 on Unix). Existing files are replaced.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    let context = || format!("writing {}", path.display());
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| CliError::io(context(), error))?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| CliError::io(context(), error))?;
    file.write_all(bytes)
        .and_then(|()| file.flush())
        .map_err(|error| CliError::io(context(), error))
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

    #[test]
    fn writes_private_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(".env");
        write_private(&path, b"A=1\n").unwrap();
        write_private(&path, b"B=2\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "B=2\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(read_optional(&dir.path().join("missing")).unwrap(), None);
    }
}
