//! Time-limited grants that let agents use an environment whose policy is `grant`.
//!
//! A person runs `envsift agent grant production --minutes 15` in their own terminal. That
//! writes `<state>/grants/<project>/production.json` (0600) with an RFC 3339 expiry. Grants are
//! per project: `<project>` is a hash of the project's absolute path.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::time::iso_from_unix;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CliError;
use crate::share::files::write_private;

/// Longest grant, in minutes (one day).
pub const MAX_MINUTES: u32 = 24 * 60;

/// One grant file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// Environment the grant is for.
    pub env: String,
    /// Absolute path of the project.
    pub project: String,
    /// When the grant was made (RFC 3339, UTC).
    pub granted_at: String,
    /// When the grant ends (RFC 3339, UTC).
    pub expires_at: String,
}

impl Grant {
    /// Whether the grant is still valid at `now` (Unix seconds).
    pub fn is_active(&self, now: i64) -> bool {
        unix_from_iso(&self.expires_at).is_some_and(|expires| now < expires)
    }
}

/// The grants of one project.
#[derive(Debug, Clone)]
pub struct Grants {
    dir: PathBuf,
    project: String,
}

impl Grants {
    /// Grants of the project at `root`, stored under the state directory `state`.
    pub fn for_project(state: &Path, root: &Path) -> Self {
        let absolute = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let project = absolute.to_string_lossy().into_owned();
        let digest = Sha256::digest(project.as_bytes());
        let mut key = String::with_capacity(16);
        for byte in digest.iter().take(8) {
            let _ = write!(key, "{byte:02x}");
        }
        Self {
            dir: state.join("grants").join(key),
            project,
        }
    }

    /// Path of the grant file of `env`.
    pub fn path(&self, env: &str) -> PathBuf {
        self.dir.join(format!("{env}.json"))
    }

    /// Grants `env` for `minutes` from `now` (Unix seconds), replacing an earlier grant.
    pub fn grant(&self, env: &str, minutes: u32, now: i64) -> Result<Grant, CliError> {
        let grant = Grant {
            env: env.to_owned(),
            project: self.project.clone(),
            granted_at: iso_from_unix(now),
            expires_at: iso_from_unix(now + i64::from(minutes) * 60),
        };
        let mut text = serde_json::to_string_pretty(&grant)?;
        text.push('\n');
        write_private(&self.path(env), text.as_bytes())?;
        Ok(grant)
    }

    /// The grant of `env` when it exists, is readable and has not expired at `now`.
    pub fn active(&self, env: &str, now: i64) -> Option<Grant> {
        let text = fs::read_to_string(self.path(env)).ok()?;
        let grant: Grant = serde_json::from_str(&text).ok()?;
        (grant.env == env && grant.is_active(now)).then_some(grant)
    }

    /// Active grants, sorted by environment.
    pub fn list(&self, now: i64) -> Vec<Grant> {
        let mut envs = self.stored_envs();
        envs.sort();
        envs.iter()
            .filter_map(|env| self.active(env, now))
            .collect()
    }

    /// Removes the grant of `env`, or every grant of the project. Returns the environments
    /// whose grant files were removed.
    pub fn revoke(&self, env: Option<&str>) -> Result<Vec<String>, CliError> {
        let envs = match env {
            Some(env) => vec![env.to_owned()],
            None => self.stored_envs(),
        };
        let mut removed = Vec::new();
        for env in envs {
            let path = self.path(&env);
            match fs::remove_file(&path) {
                Ok(()) => removed.push(env),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    let context = format!("removing {}", path.display());
                    return Err(CliError::io(context, error));
                }
            }
        }
        removed.sort();
        Ok(removed)
    }

    fn stored_envs(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                name.strip_suffix(".json").map(str::to_owned)
            })
            .collect()
    }
}

/// Parses `YYYY-MM-DDTHH:MM:SSZ` (UTC) into Unix seconds.
pub fn unix_from_iso(text: &str) -> Option<i64> {
    const TEMPLATE: &[u8] = b"0000-00-00T00:00:00Z";
    let bytes = text.as_bytes();
    let well_formed = bytes.len() == TEMPLATE.len()
        && bytes.iter().zip(TEMPLATE).all(|(&byte, &expected)| {
            if expected == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == expected
            }
        });
    if !well_formed {
        return None;
    }
    let number = |start: usize, end: usize| text.get(start..end)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let valid = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60;
    if !valid {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_it_formats() {
        for unix in [0, 951_782_400, 1_700_000_000, 1_893_456_000, 4_102_444_799] {
            assert_eq!(unix_from_iso(&iso_from_unix(unix)), Some(unix));
        }
        assert_eq!(unix_from_iso("2026-13-01T00:00:00Z"), None);
        assert_eq!(unix_from_iso("2026-01-01 00:00:00Z"), None);
        assert_eq!(unix_from_iso("soon"), None);
    }

    #[test]
    fn grants_expire_and_can_be_revoked() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let grants = Grants::for_project(state.path(), project.path());
        let now = 1_900_000_000;
        assert_eq!(grants.active("production", now), None);

        let grant = grants.grant("production", 15, now).unwrap();
        assert_eq!(grant.expires_at, iso_from_unix(now + 900));
        assert_eq!(grants.active("production", now + 899), Some(grant.clone()));
        assert_eq!(grants.active("production", now + 900), None);
        assert_eq!(grants.list(now), [grant]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(grants.path("production")).unwrap();
            assert_eq!(mode.permissions().mode() & 0o777, 0o600);
        }

        grants.grant("staging", 5, now).unwrap();
        assert_eq!(grants.revoke(Some("production")).unwrap(), ["production"]);
        let none: Vec<String> = grants.revoke(Some("production")).unwrap();
        assert_eq!(none, Vec::<String>::new());
        assert_eq!(grants.revoke(None).unwrap(), ["staging"]);
        assert_eq!(grants.list(now), Vec::<Grant>::new());
    }

    #[test]
    fn grants_are_per_project() {
        let state = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let now = 1_900_000_000;
        Grants::for_project(state.path(), first.path())
            .grant("production", 15, now)
            .unwrap();
        let other = Grants::for_project(state.path(), second.path());
        assert_eq!(other.active("production", now), None);
    }

    #[test]
    fn ignores_broken_grant_files() {
        let state = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let grants = Grants::for_project(state.path(), project.path());
        write_private(&grants.path("production"), b"{not json").unwrap();
        assert_eq!(grants.active("production", 0), None);
    }
}
