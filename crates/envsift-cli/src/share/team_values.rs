//! Decrypting one team environment, shared by `team pull`, `run` and `setup`.

use std::path::Path;

use envsift_crypto::team::Team;
use zeroize::Zeroizing;

use super::identities;
use crate::commands::Context;
use crate::commands::team::resolve_env;
use crate::error::CliError;

/// The decrypted values of one team environment.
pub struct TeamValues {
    /// Environment name, for example `development`.
    pub env: String,
    /// Name and value pairs in file order.
    pub values: Vec<(String, Zeroizing<String>)>,
}

impl TeamValues {
    /// The value of `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Whether the project uses team mode (`.envsift/team.toml`).
pub fn exists(root: &Path) -> bool {
    Team::exists(root)
}

/// Decrypts `env` (or the default environment, see [`resolve_env`]) with the user's identities.
pub fn decrypt(
    ctx: &Context,
    identity: Option<&Path>,
    env: Option<&str>,
) -> Result<TeamValues, CliError> {
    let team = Team::load(&ctx.root)?;
    let env = resolve_env(&team, env)?;
    let file = team.read_env(&env)?;
    let identities = identities::load(ctx, identity)?;
    let key = file.unlock(&identities)?;
    let values = file.decrypt_all(&key)?;
    Ok(TeamValues { env, values })
}
