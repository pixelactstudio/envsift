//! `envsift drift`: compare variable names on hosting platforms with the project.
//!
//! Only names are compared. A variable is *missing* when `.env.example` needs it (not
//! `@optional`) but the platform does not have it, and *extra* when the platform has it but
//! neither `.env.example` nor the code mentions it. GitHub is compared with the `secrets.X` and
//! `vars.X` references in `.github/workflows`. Exit code 1 means drift was found.

pub mod http;
pub mod providers;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use clap::Args;
use envsift_core::findings::is_builtin;
use envsift_core::scanner::{ScanOptions, scan};
use serde::Serialize;

use self::http::Http;
use self::providers::{Lookup, Platform, Provider};
use super::{CommandResult, Context, setup};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::failed;

/// Arguments for `envsift drift`.
#[derive(Debug, Clone, Args)]
pub struct DriftArgs {
    /// Check Vercel (VERCEL_TOKEN).
    #[arg(long)]
    pub vercel: bool,

    /// Check Netlify (NETLIFY_AUTH_TOKEN).
    #[arg(long)]
    pub netlify: bool,

    /// Check Cloudflare Pages or Workers (CLOUDFLARE_API_TOKEN).
    #[arg(long)]
    pub cloudflare: bool,

    /// Check Railway (RAILWAY_TOKEN).
    #[arg(long)]
    pub railway: bool,

    /// Check Fly.io (FLY_API_TOKEN).
    #[arg(long)]
    pub fly: bool,

    /// Check GitHub Actions secrets and variables (GITHUB_TOKEN).
    #[arg(long)]
    pub github: bool,

    /// Platform environment to compare, for example production.
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,
}

impl DriftArgs {
    /// Providers named by flags.
    fn selected(&self) -> Vec<Provider> {
        let flags = [
            (self.vercel, Provider::Vercel),
            (self.netlify, Provider::Netlify),
            (self.cloudflare, Provider::Cloudflare),
            (self.railway, Provider::Railway),
            (self.fly, Provider::Fly),
            (self.github, Provider::Github),
        ];
        flags
            .into_iter()
            .filter_map(|(on, provider)| on.then_some(provider))
            .collect()
    }
}

/// Names the project knows about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Local {
    /// Variables in `.env.example` / `.env.schema`.
    pub example: BTreeSet<String>,
    /// Example variables marked `@optional`.
    pub optional: BTreeSet<String>,
    /// Variables the code and config mention (GitHub workflows excluded).
    pub code: BTreeSet<String>,
    /// `secrets.X` and `vars.X` in GitHub workflows.
    pub workflows: BTreeSet<String>,
}

impl Local {
    /// Reads the example file, scans the code and the workflows.
    pub fn read(root: &Path) -> Result<Self, CliError> {
        let mut local = Self::default();
        if let Some(schema) = setup::read_schema(root)? {
            for item in &schema.items {
                local.example.insert(item.name.clone());
                if !item.required {
                    local.optional.insert(item.name.clone());
                }
            }
        }
        let scanned = scan(root, &ScanOptions::default())
            .map_err(|error| CliError::Usage(error.to_string()))?;
        local.code = scanned
            .usages
            .iter()
            .filter(|usage| usage.language != "github-actions")
            .map(|usage| usage.variable.clone())
            .filter(|name| !is_builtin(name))
            .collect();
        local.workflows = workflow_references(root);
        Ok(local)
    }

    /// Names a platform must have: required example names, or the code's names when there is
    /// no example file.
    fn required(&self) -> BTreeSet<&str> {
        if self.example.is_empty() {
            return self.code.iter().map(String::as_str).collect();
        }
        self.example
            .difference(&self.optional)
            .map(String::as_str)
            .collect()
    }

    fn knows(&self, name: &str) -> bool {
        self.example.contains(name) || self.code.contains(name)
    }
}

/// `secrets.X` and `vars.X` in `.github/workflows/*.yml`.
pub fn workflow_references(root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Ok(entries) = fs::read_dir(root.join(".github").join("workflows")) else {
        return names;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_yaml = path
            .extension()
            .is_some_and(|extension| extension == "yml" || extension == "yaml");
        if !is_yaml {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            names.extend(references_in(&text));
        }
    }
    names
}

/// Names after `secrets.` or `vars.` in workflow text, without `GITHUB_TOKEN`.
fn references_in(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for prefix in ["secrets.", "vars."] {
        for (start, _) in text.match_indices(prefix) {
            let before = text[..start].chars().next_back();
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
                continue;
            }
            let rest = &text[start + prefix.len()..];
            let len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let name = &rest[..len];
            if !name.is_empty() && name != "GITHUB_TOKEN" {
                names.push(name.to_owned());
            }
        }
    }
    names
}

/// Drift on one platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Drift {
    /// Platform name.
    pub provider: &'static str,
    /// Project, site, app, Worker or repository.
    pub target: String,
    /// Platform environment, when limited to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Number of names on the platform.
    pub names: usize,
    /// Needed by the project, not on the platform.
    pub missing: Vec<String>,
    /// On the platform, unknown to the project.
    pub extra: Vec<String>,
}

impl Drift {
    /// Whether anything differs.
    pub fn has_drift(&self) -> bool {
        !self.missing.is_empty() || !self.extra.is_empty()
    }

    /// `vercel (production)`.
    pub fn label(&self) -> String {
        match &self.environment {
            Some(environment) => format!("{} ({environment})", self.provider),
            None => self.provider.to_owned(),
        }
    }
}

/// Compares one platform with the project.
pub fn compare(platform: &Platform, local: &Local) -> Drift {
    let provider = platform.provider;
    let names = &platform.names;
    let managed = |name: &str| provider.is_managed(name) || is_builtin(name);
    let (missing, extra) = if provider == Provider::Github {
        let missing = local
            .workflows
            .iter()
            .filter(|name| !names.contains(*name))
            .cloned()
            .collect();
        let extra = names
            .iter()
            .filter(|name| !local.workflows.contains(*name) && !managed(name.as_str()))
            .cloned()
            .collect();
        (missing, extra)
    } else {
        let missing = local
            .required()
            .into_iter()
            .filter(|name| !names.contains(*name) && !managed(*name))
            .map(str::to_owned)
            .collect();
        let extra = names
            .iter()
            .filter(|name| !local.knows(name.as_str()) && !managed(name.as_str()))
            .cloned()
            .collect();
        (missing, extra)
    };
    Drift {
        provider: provider.as_str(),
        target: platform.target.clone(),
        environment: platform.environment.clone(),
        names: names.len(),
        missing,
        extra,
    }
}

/// Which providers to check and what to do when one fails.
pub struct Request<'a> {
    /// Providers to check; empty means every provider with a token.
    pub providers: &'a [Provider],
    /// Platform environment.
    pub environment: Option<&'a str>,
}

/// Fetches and compares the requested providers. Errors name the provider.
pub fn detect(
    root: &Path,
    request: &Request<'_>,
    local: &Local,
) -> Vec<(Provider, Result<Drift, String>)> {
    let http = Http::new();
    let lookup = Lookup {
        root,
        env: &process_env,
        http: &http,
        environment: request.environment,
    };
    let providers: Vec<Provider> = if request.providers.is_empty() {
        Provider::ALL
            .into_iter()
            .filter(|provider| lookup.token(*provider).is_some())
            .collect()
    } else {
        request.providers.to_vec()
    };
    providers
        .into_iter()
        .map(|provider| {
            let result = providers::fetch(provider, &lookup).map(|found| compare(&found, local));
            (provider, result)
        })
        .collect()
}

#[derive(Serialize)]
struct DriftReport<'a> {
    drift: bool,
    providers: &'a [Drift],
}

/// Runs `envsift drift`.
pub fn run(ctx: &Context, args: &DriftArgs) -> CommandResult {
    let selected = args.selected();
    let request = Request {
        providers: &selected,
        environment: args.env.as_deref(),
    };
    let local = Local::read(&ctx.root)?;
    let results = detect(&ctx.root, &request, &local);
    if results.is_empty() {
        let tokens: Vec<&str> = Provider::ALL
            .iter()
            .map(|provider| provider.token_envs()[0])
            .collect();
        return Err(CliError::Usage(format!(
            "no platform token found; set one of {} or pass a flag such as --vercel",
            tokens.join(", ")
        )));
    }
    let mut drifts = Vec::new();
    for (provider, result) in results {
        let drift =
            result.map_err(|message| failed("drift_provider", format!("{provider}: {message}")))?;
        drifts.push(drift);
    }
    let found = drifts.iter().any(Drift::has_drift);
    if ctx.output.is_json() {
        ctx.output.json(&DriftReport {
            drift: found,
            providers: &drifts,
        })?;
    } else {
        for line in render_table(&drifts) {
            ctx.output.line(&line);
        }
        if found {
            ctx.output
                .warn("Drift found between the project and its platforms.");
        } else {
            ctx.output.success("Every platform matches the project.");
        }
    }
    Ok(if found {
        ExitStatus::Findings
    } else {
        ExitStatus::Success
    })
}

/// A table with one row per platform, then the names that differ.
pub fn render_table(drifts: &[Drift]) -> Vec<String> {
    let header = ["PLATFORM", "TARGET", "NAMES", "MISSING", "EXTRA"];
    let rows: Vec<[String; 5]> = drifts
        .iter()
        .map(|drift| {
            [
                drift.label(),
                drift.target.clone(),
                drift.names.to_string(),
                drift.missing.len().to_string(),
                drift.extra.len().to_string(),
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let format_row = |cells: [&str; 5]| -> String {
        let padded: Vec<String> = cells
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        padded.join("  ").trim_end().to_owned()
    };
    let mut lines = vec![format_row(header)];
    for row in &rows {
        let cells = [
            row[0].as_str(),
            row[1].as_str(),
            row[2].as_str(),
            row[3].as_str(),
            row[4].as_str(),
        ];
        lines.push(format_row(cells));
    }
    for drift in drifts {
        let label = drift.label();
        if !drift.missing.is_empty() {
            lines.push(String::new());
            lines.push(format!("Missing on {label}: {}", drift.missing.join(", ")));
        }
        if !drift.extra.is_empty() {
            lines.push(String::new());
            lines.push(format!("Only on {label}: {}", drift.extra.join(", ")));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn local() -> Local {
        Local {
            example: set(&["DATABASE_URL", "STRIPE_KEY", "DEBUG"]),
            optional: set(&["DEBUG"]),
            code: set(&["DATABASE_URL", "STRIPE_KEY", "SENTRY_DSN"]),
            workflows: set(&["NPM_TOKEN", "DEPLOY_KEY"]),
        }
    }

    fn platform(provider: Provider, names: &[&str]) -> Platform {
        Platform {
            provider,
            target: "shop".into(),
            environment: Some("production".into()),
            names: set(names),
        }
    }

    #[test]
    fn compares_names_with_the_example() {
        let found = platform(
            Provider::Vercel,
            &["DATABASE_URL", "OLD_FLAG", "VERCEL_URL", "SENTRY_DSN"],
        );
        let drift = compare(&found, &local());
        assert_eq!(drift.missing, ["STRIPE_KEY"]);
        assert_eq!(drift.extra, ["OLD_FLAG"]);
        assert_eq!(drift.names, 4);
        assert!(drift.has_drift());
        assert_eq!(drift.label(), "vercel (production)");
    }

    #[test]
    fn compares_github_with_workflows() {
        let found = platform(Provider::Github, &["NPM_TOKEN", "UNUSED", "GITHUB_PAT_X"]);
        let drift = compare(&found, &local());
        assert_eq!(drift.missing, ["DEPLOY_KEY"]);
        assert_eq!(drift.extra, ["UNUSED"]);
    }

    #[test]
    fn uses_code_names_without_an_example() {
        let local = Local {
            code: set(&["A", "B", "NODE_ENV"]),
            ..Local::default()
        };
        let drift = compare(&platform(Provider::Fly, &["A", "FLY_REGION"]), &local);
        assert_eq!(drift.missing, ["B"]);
        assert_eq!(drift.extra, Vec::<String>::new());
        assert!(drift.has_drift());
    }

    #[test]
    fn finds_workflow_references() {
        let text = "env:\n  TOKEN: ${{ secrets.NPM_TOKEN }}\n  X: ${{ vars.REGION }}\n  \
                    Y: ${{ secrets.GITHUB_TOKEN }}\n  Z: ${{ github.secrets.NOPE }}\n";
        assert_eq!(references_in(text), ["NPM_TOKEN", "REGION"]);
    }

    #[test]
    fn renders_a_table() {
        let drift = compare(&platform(Provider::Vercel, &["DATABASE_URL"]), &local());
        let lines = render_table(&[drift]);
        assert_eq!(
            lines,
            [
                "PLATFORM             TARGET  NAMES  MISSING  EXTRA",
                "vercel (production)  shop    1      1        0",
                "",
                "Missing on vercel (production): STRIPE_KEY",
            ]
        );
    }
}
