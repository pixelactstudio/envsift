//! The rotation checklist of `envsift panic`, kept in `.envsift/panic-state.json`.
//!
//! The file holds variable names, providers and revoke URLs only, never values or
//! fingerprints, and it is added to `.gitignore`.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use envsift_core::time::{iso_from_unix, now_unix};
use serde::{Deserialize, Serialize};

use super::history::CommittedFile;
use crate::error::CliError;

/// Path of the state file, relative to the repository root.
pub const STATE_PATH: &str = ".envsift/panic-state.json";

/// Version of the state file format.
const STATE_VERSION: u32 = 1;

/// One secret to rotate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    /// `path:VARIABLE`.
    pub id: String,
    /// Env file it was committed in.
    pub path: String,
    /// Variable name.
    pub variable: String,
    /// Who issued it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Where to revoke or rotate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<String>,
    /// Whether the user said it is rotated.
    #[serde(default)]
    pub rotated: bool,
    /// When it was marked rotated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotated_at: Option<String>,
}

impl Item {
    /// Marks the item rotated now.
    pub fn mark_rotated(&mut self) {
        self.rotated = true;
        self.rotated_at = Some(iso_from_unix(now_unix()));
    }
}

/// The saved checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checklist {
    /// Format version.
    pub version: u32,
    /// Secrets to rotate.
    pub items: Vec<Item>,
}

impl Checklist {
    /// Items for the leaks found in history, keeping answers saved earlier.
    pub fn build(files: &[CommittedFile], saved: Option<&Checklist>) -> Self {
        let saved_items: &[Item] = match saved {
            Some(saved) => &saved.items,
            None => &[],
        };
        let mut items = Vec::new();
        for file in files {
            for leak in &file.leaks {
                let id = format!("{}:{}", file.path, leak.variable);
                let previous = saved_items.iter().find(|item| item.id == id);
                items.push(Item {
                    path: file.path.clone(),
                    variable: leak.variable.clone(),
                    provider: leak.provider.clone(),
                    revoke_url: leak.revoke_url.clone(),
                    rotated: previous.is_some_and(|item| item.rotated),
                    rotated_at: previous.and_then(|item| item.rotated_at.clone()),
                    id,
                });
            }
        }
        Self {
            version: STATE_VERSION,
            items,
        }
    }

    /// Items still to rotate.
    pub fn pending(&self) -> usize {
        self.items.iter().filter(|item| !item.rotated).count()
    }

    /// Reads the saved checklist; a missing or unreadable file gives `None`.
    pub fn load(root: &Path) -> Option<Self> {
        let text = fs::read_to_string(root.join(STATE_PATH)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Writes the checklist and makes sure git ignores it.
    pub fn save(&self, root: &Path) -> Result<(), CliError> {
        let path = root.join(STATE_PATH);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| CliError::io("could not create .envsift", error))?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, format!("{json}\n"))
            .map_err(|error| CliError::io("could not write the panic checklist", error))?;
        ensure_ignored(root)
    }
}

/// Adds the state file to `.gitignore` unless git already ignores it.
fn ensure_ignored(root: &Path) -> Result<(), CliError> {
    let ignored = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "-q", "--no-index", "--", STATE_PATH])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if ignored {
        return Ok(());
    }
    let path = root.join(".gitignore");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if text.lines().any(lists_state) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# envsift panic checklist\n/");
    text.push_str(STATE_PATH);
    text.push('\n');
    fs::write(&path, text)
        .map_err(|error| CliError::io("could not update .gitignore", error))
}

fn lists_state(line: &str) -> bool {
    line.trim().trim_start_matches('/') == STATE_PATH
}

#[cfg(test)]
mod tests {
    use envsift_core::rules::Severity;

    use super::*;
    use crate::ops::history::Leak;

    fn file(path: &str, variable: &str) -> CommittedFile {
        CommittedFile {
            path: path.to_owned(),
            commits: Vec::new(),
            tracked: false,
            leaks: vec![Leak {
                variable: variable.to_owned(),
                label: "Stripe live secret key".to_owned(),
                provider: Some("Stripe".to_owned()),
                severity: Severity::Critical,
                revoke_url: Some("https://dashboard.stripe.com/apikeys".to_owned()),
                masked: vec!["sk_l••••dc".to_owned()],
            }],
        }
    }

    #[test]
    fn keeps_saved_answers_and_ignores_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let files = vec![file(".env", "STRIPE_KEY"), file(".env", "OTHER_KEY")];
        let mut checklist = Checklist::build(&files, None);
        assert_eq!(checklist.pending(), 2);
        checklist.items[0].mark_rotated();
        checklist.save(dir.path()).unwrap();

        let saved = Checklist::load(dir.path()).unwrap();
        let rebuilt = Checklist::build(&files, Some(&saved));
        assert_eq!(rebuilt.pending(), 1);
        assert!(rebuilt.items[0].rotated);

        let text = fs::read_to_string(dir.path().join(STATE_PATH)).unwrap();
        assert!(!text.contains("sk_l"));
        let ignore = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert!(ignore.contains("/.envsift/panic-state.json"));
        checklist.save(dir.path()).unwrap();
        let again = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(again, ignore);
    }
}
