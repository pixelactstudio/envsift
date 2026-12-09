//! `envsift exposed`: find secrets exposed on this machine.

use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::rules::Severity;

use super::scan::plural;
use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::ops::exposed::{self, CODE_DIRS, Exposed, Exposure, ScanOptions, places};
use crate::ops::{HOME_ENV, home_dir};
use crate::output::Output;
use crate::share::failed;

/// Arguments for `envsift exposed`.
#[derive(Debug, Clone, Args)]
pub struct ExposedArgs {
    /// Directories to search for `.env` files (default: common code directories).
    #[arg(long, value_name = "DIR", num_args = 1..)]
    pub roots: Vec<PathBuf>,

    /// Skip shell history files.
    #[arg(long)]
    pub no_history: bool,

    /// Home directory to scan (for tests; ENVSIFT_HOME works too).
    #[arg(long, value_name = "DIR", hide = true)]
    pub home: Option<PathBuf>,
}

/// Runs `envsift exposed`.
pub fn run(ctx: &Context, args: &ExposedArgs) -> CommandResult {
    let history = !args.no_history;
    let options = scan_options(&ctx.root, &args.roots, args.home.clone(), history)?;
    let fingerprinter = new_fingerprinter()?;
    let result = exposed::scan(&options, &fingerprinter);
    if ctx.output.is_json() {
        ctx.output.json(&result)?;
    } else {
        print(ctx.output, &result);
    }
    if result.exposures.is_empty() {
        Ok(ExitStatus::Success)
    } else {
        Ok(ExitStatus::Findings)
    }
}

/// What to scan: the home directory, and `roots` or the project plus the code folders that
/// exist in the home directory.
pub fn scan_options(
    project: &Path,
    roots: &[PathBuf],
    home: Option<PathBuf>,
    history: bool,
) -> Result<ScanOptions, CliError> {
    let Some(home) = home_dir(home) else {
        let message = format!("could not find the home directory; set {HOME_ENV}");
        return Err(CliError::Usage(message));
    };
    let home = fs::canonicalize(&home).unwrap_or(home);
    let mut candidates: Vec<PathBuf> = if roots.is_empty() {
        let code = CODE_DIRS.iter().map(|name| home.join(name));
        std::iter::once(project.to_path_buf()).chain(code).collect()
    } else {
        roots.to_vec()
    };
    candidates.retain(|root| root.is_dir());
    Ok(ScanOptions {
        roots: distinct_roots(candidates),
        home,
        history,
    })
}

/// Canonical roots without duplicates or folders inside another root.
fn distinct_roots(candidates: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = candidates
        .into_iter()
        .map(|root| fs::canonicalize(&root).unwrap_or(root))
        .collect();
    roots.sort();
    roots.dedup();
    let mut kept: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !kept.iter().any(|parent| root.starts_with(parent)) {
            kept.push(root);
        }
    }
    kept
}

/// A fingerprinter with a fresh salt.
pub fn new_fingerprinter() -> Result<Fingerprinter, CliError> {
    Fingerprinter::new().map_err(|error| failed("fingerprint", error.to_string()))
}

fn print(output: Output, result: &Exposed) {
    let files = plural(result.files, "file");
    if result.exposures.is_empty() {
        output.success(&format!("No exposed secrets found ({files} checked)."));
        return;
    }
    let value = result.score.value;
    let grade = result.score.grade.as_str();
    let secrets = plural(result.exposures.len(), "secret");
    let where_found = places(result.places());
    output.line(&format!(
        "Exposure score {value} ({grade}): {secrets} in {where_found}."
    ));
    for exposure in &result.exposures {
        output.line("");
        print_exposure(output, exposure);
    }
    output.line("");
    output.line("Rotate anything that was readable by other people or tools, then clean up.");
}

fn print_exposure(output: Output, exposure: &Exposure) {
    let marker = match exposure.severity {
        Severity::Critical | Severity::High => "✗",
        _ => "!",
    };
    let severity = exposure.severity.as_str();
    let provider = match exposure.provider.as_deref() {
        Some(provider) if !exposure.label.starts_with(provider) => format!(" ({provider})"),
        _ => String::new(),
    };
    let count = places(exposure.locations.len());
    let label = &exposure.label;
    let masked = &exposure.masked;
    output.line(&format!(
        "{marker} {severity:<8} {label}{provider}  {masked}  found in {count}"
    ));
    for location in &exposure.locations {
        output.line(&format!("    {}", location.label()));
    }
    for fix in &exposure.fixes {
        output.line(&format!("    fix: {fix}"));
    }
    if let Some(url) = &exposure.revoke_url {
        output.line(&format!("    rotate: {url}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_nested_and_missing_roots() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let code = base.join("code");
        let app = code.join("app");
        fs::create_dir_all(&app).unwrap();
        let roots = distinct_roots(vec![app.clone(), code.clone(), code.clone()]);
        assert_eq!(roots, vec![code.clone()]);
        let options = scan_options(&app, &[], Some(base.clone()), true).unwrap();
        assert_eq!(options.roots, vec![code]);
        assert_eq!(options.home, base);
    }
}
