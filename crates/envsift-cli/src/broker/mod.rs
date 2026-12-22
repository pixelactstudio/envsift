//! The secret broker: agents use env values without reading them.
//!
//! Everything that hands out values goes through [`gate`]: it applies the policy, asks a person
//! when needed and writes the log.
//!
//! - [`values`]: values from team mode or the project's `.env*` files, and what to scrub.
//! - [`policy`]: what agents may use, and which policy file changes a person trusted.
//! - [`caller`]: whether a person, an agent or something else started envsift, and
//!   [`unattended`]: whether anybody is there to ask.
//! - [`grants`] and [`approvals`]: permissions a person gives, for some minutes or for one run.
//! - [`fakes`]: fake keys, and the proxy that puts the real ones into requests to their hosts;
//!   [`agreed`]: the hosts that a person had to confirm for that.
//! - [`seal`]: the format of those records.
//! - [`pause`]: a switch that stops all of this for agents.
//! - [`process`]: child processes whose output goes through the scrubber.
//! - [`lock`]: keeps an agent away from every value at the level of the operating system.
//! - [`audit`]: the JSONL log of agent runs (names only), and [`display`] for command lines.
//! - [`mcp`]: the MCP server behind `envsift mcp`.
//! - [`status`]: what is protected in a project and what is not.
//! - [`setup`], [`json`] and [`diff`]: the files `envsift agent init` writes, and their preview.

pub mod agreed;
pub mod approvals;
pub mod audit;
pub mod caller;
pub mod diff;
pub mod display;
pub mod fakes;
pub mod gate;
pub mod grants;
pub mod json;
pub mod lock;
pub mod mcp;
pub mod pause;
pub mod policy;
pub mod process;
#[cfg(unix)]
pub mod screen;
pub mod seal;
pub mod setup;
pub mod status;
pub mod unattended;
pub mod values;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use sha2::{Digest, Sha256};

/// The guide for people, for messages: they do not have this repository.
pub const GUIDE: &str = "https://github.com/pixelactstudio/envsift/blob/main/docs/agents.md";

/// The folder that approvals and the scrubber work on: the outermost git repository around
/// `root`, or `root` itself outside one. The home folder does not count, because some people keep
/// their dotfiles in a repository.
pub fn project_base(root: &Path) -> PathBuf {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let home = BaseDirs::new().and_then(|base| fs::canonicalize(base.home_dir()).ok());
    let outermost = root
        .ancestors()
        .take_while(|folder| Some(*folder) != home.as_deref())
        .filter(|folder| folder.join(".git").exists())
        .last();
    outermost.unwrap_or(&root).to_path_buf()
}

/// A short folder or file name for a project path.
fn project_key(project: &str) -> String {
    hex(&Sha256::digest(project.as_bytes())[..8])
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_is_the_outermost_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let app = root.join("repo").join("apps").join("web");
        fs::create_dir_all(&app).unwrap();
        assert_eq!(project_base(&app), app);
        fs::create_dir(root.join("repo").join(".git")).unwrap();
        assert_eq!(project_base(&app), root.join("repo"));
        // A repository made inside the project does not hide the project around it.
        fs::create_dir(app.join(".git")).unwrap();
        assert_eq!(project_base(&app), root.join("repo"));
    }
}
