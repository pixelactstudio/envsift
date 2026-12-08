//! Decrypting team environments, shared by `team pull`, `run`, `setup`, `exec`, `mcp` and `mask`.

use std::path::Path;

use envsift_crypto::identity::Identities;
use envsift_crypto::team::Team;
use zeroize::Zeroizing;

use super::identities;
use crate::commands::Context;
use crate::commands::team::resolve_env;
use crate::error::CliError;

/// Decrypted `(name, value)` pairs of one environment, in file order.
pub type Values = Vec<(String, Zeroizing<String>)>;

/// The decrypted values of one team environment.
pub struct TeamValues {
    /// Environment name, for example `development`.
    pub env: String,
    /// Name and value pairs in file order.
    pub values: Values,
}

/// Whether the project uses team mode (`.envsift/team.toml`).
pub fn exists(root: &Path) -> bool {
    Team::exists(root)
}

/// Loads the team, picks the environment (`--env`, else the default) and decrypts it.
pub fn decrypt(
    ctx: &Context,
    env: Option<&str>,
    identity: Option<&Path>,
) -> Result<TeamValues, CliError> {
    let team = Team::load(&ctx.root)?;
    let env = resolve_env(&team, env)?;
    let values = decrypt_env(ctx, &team, &env, identity)?;
    Ok(TeamValues { env, values })
}

/// Decrypts the environment `env` of `team` with the identities from `-i` or the defaults.
pub fn decrypt_env(
    ctx: &Context,
    team: &Team,
    env: &str,
    identity: Option<&Path>,
) -> Result<Values, CliError> {
    let identities = identities::load(ctx, identity)?;
    decrypt_with(team, env, &identities)
}

/// Decrypts the environment `env` of `team` with already loaded identities.
pub fn decrypt_with(team: &Team, env: &str, identities: &Identities) -> Result<Values, CliError> {
    let file = team.read_env(env)?;
    let key = file.unlock(identities)?;
    Ok(file.decrypt_all(&key)?)
}
