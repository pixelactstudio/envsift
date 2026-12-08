//! `envsift drift`: compare variable names on hosting platforms with the project.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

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

/// Runs `envsift drift`.
pub fn run(_ctx: &Context, _args: &DriftArgs) -> CommandResult {
    not_implemented("drift")
}
