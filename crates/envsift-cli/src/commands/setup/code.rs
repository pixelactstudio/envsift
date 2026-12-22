//! What the code of an app says about variables: which ones it reads and where, and which ones it
//! needs or can do without.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use envsift_core::automatic;
use envsift_core::inventory::CONFIG_LANGUAGES;
use envsift_core::needs::{self, Need, runs_at_start};
use envsift_core::scanner::{ScanOptions, Scope, Usage, scan};

use super::apps::Job;
use crate::error::CliError;
use crate::share::files::relative;

/// The code of the apps that one env file is for.
pub struct Code {
    /// Folder that file names are shown relative to.
    base: PathBuf,
    /// Folders with code of other apps.
    skipped: Vec<PathBuf>,
    /// By folder: every mention of a variable, without those in the code of other apps, and every
    /// file.
    folders: Vec<(PathBuf, Vec<Usage>, Vec<String>)>,
}

impl Code {
    /// Reads the folders of a job.
    pub fn read(job: &Job) -> Result<Self, CliError> {
        let mut folders = Vec::new();
        for folder in &job.code {
            let scanned = scan(folder, &ScanOptions::default());
            let scanned = scanned.map_err(|error| CliError::Usage(error.to_string()))?;
            let is_own = |usage: &Usage| {
                let path = folder.join(&usage.file);
                !job.skipped.iter().any(|skipped| path.starts_with(skipped))
            };
            let usages = scanned.usages.into_iter().filter(is_own).collect();
            folders.push((folder.clone(), usages, scanned.files));
        }
        Ok(Self {
            base: job.base.clone(),
            skipped: job.skipped.clone(),
            folders,
        })
    }

    /// Every name in the code, also in tests and in files for tools.
    pub fn names(&self) -> BTreeSet<&str> {
        let usages = self.folders.iter().flat_map(|(_, usages, _)| usages);
        usages.map(|usage| usage.variable.as_str()).collect()
    }

    /// The variables that the app reads when it runs and that the project has to set, each with
    /// the first place that reads it, such as `src/db.ts:3`.
    pub fn reads(&self) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        for (folder, usages, _) in &self.folders {
            for usage in usages.iter().filter(|usage| is_for_the_project(usage)) {
                found.entry(usage.variable.clone()).or_insert_with(|| {
                    let file = relative(&self.base, &folder.join(&usage.file));
                    format!("{file}:{}", usage.line)
                });
            }
        }
        found
    }

    /// What the code says about `names`: which ones it needs to start, and which ones it can do
    /// without.
    pub fn needs(&self, names: &BTreeSet<String>) -> BTreeMap<String, Need> {
        let mut found: BTreeMap<String, Need> = BTreeMap::new();
        for (folder, usages, files) in &self.folders {
            for (name, mut need) in needs::find(folder, usages, files, names, &self.skipped) {
                need.file = relative(&self.base, &folder.join(&need.file));
                let known = found.get(&name);
                if known.is_none_or(|known| need.required && !known.required) {
                    found.insert(name, need);
                }
            }
        }
        found
    }
}

/// Whether code of the app reads the variable, and not the system or a platform sets it.
fn is_for_the_project(usage: &Usage) -> bool {
    usage.scope() == Scope::App
        && !CONFIG_LANGUAGES.contains(&usage.language.as_str())
        && runs_at_start(&usage.file)
        && automatic::set_by(&usage.variable).is_none()
}
