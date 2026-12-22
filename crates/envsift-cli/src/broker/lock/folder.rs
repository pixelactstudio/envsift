//! The folder of a running lock.
//!
//! ```text
//! /tmp/envsift-<user>/<id>/
//!   outside        only exists outside, which is how the two sides tell where they are
//!   lock.json      what the lock is for, see `Spec`
//!   in/            all that the inside sees of this, read-only
//!     broker.sock
//!     files/<n>    env files without their secrets
//!     ssh/<name>   the system's SSH settings
//! ```
//!
//! The place is fixed. Many agents start MCP servers with an empty environment, so a variable
//! would not reach them.

use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use rustix::process::getuid;
use uuid::Uuid;

/// One lock's folder. The value can point to a folder that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder(PathBuf);

impl Folder {
    /// Folder of all locks of this user.
    pub fn parent() -> PathBuf {
        PathBuf::from(format!("/tmp/envsift-{}", getuid().as_raw()))
    }

    /// Makes the folder for a new lock.
    pub fn create() -> io::Result<Self> {
        let parent = Self::parent();
        if let Err(error) = private_folder(&parent) {
            if error.kind() != ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        // Everybody may write to /tmp, so somebody else could have made it first.
        let found = fs::symlink_metadata(&parent)?;
        let private = found.uid() == getuid().as_raw() && found.mode().trailing_zeros() >= 6;
        if !found.is_dir() || !private {
            let message = format!("{} belongs to somebody else", parent.display());
            return Err(io::Error::other(message));
        }
        let mut id = Uuid::new_v4().simple().to_string();
        id.truncate(8);
        let folder = Self(parent.join(id));
        private_folder(&folder.0)?;
        fs::write(folder.marker(), "")?;
        for inside in [folder.shared(), folder.copies(), folder.ssh()] {
            private_folder(&inside)?;
        }
        Ok(folder)
    }

    /// The folder at a path that another envsift process passed on.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// The lock around this process, if there is one.
    pub fn around() -> Option<Self> {
        let locks = fs::read_dir(Self::parent()).ok()?;
        locks
            .flatten()
            .map(|entry| Self(entry.path()))
            .find(|folder| folder.socket().exists() && !folder.marker().exists())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn marker(&self) -> PathBuf {
        self.0.join("outside")
    }

    pub fn spec(&self) -> PathBuf {
        self.0.join("lock.json")
    }

    /// The part that the inside sees.
    pub fn shared(&self) -> PathBuf {
        self.0.join("in")
    }

    pub fn socket(&self) -> PathBuf {
        self.shared().join("broker.sock")
    }

    pub fn copies(&self) -> PathBuf {
        self.shared().join("files")
    }

    pub fn ssh(&self) -> PathBuf {
        self.shared().join("ssh")
    }

    /// Deletes everything. The marker goes last: without it this would look like the inside.
    pub fn remove(&self) {
        let _shared = fs::remove_dir_all(self.shared());
        let _rest = fs::remove_dir_all(&self.0);
    }
}

fn private_folder(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}
