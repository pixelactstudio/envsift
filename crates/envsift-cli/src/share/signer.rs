//! Who signs what `envsift send` makes.
//!
//! A signature costs the sender nothing when their SSH key has no passphrase or is in the ssh
//! agent, so then it is always there. It only helps when the recipient can check it, which means
//! that the key has to be on the sender's GitHub profile.

use std::path::Path;

use envsift_crypto::github::{GitHub, KeySource};
use envsift_crypto::identity::{PassphrasePrompt, no_passphrase};
use envsift_crypto::keys::{PublicKey, parse_keys};
use envsift_crypto::sign::SigningKey;
use zeroize::Zeroizing;

use super::files::resolve;
use super::identities::{default_signing_key, default_ssh_keys};
use super::prompt::passphrase_prompt;
use super::tools::{agent_keys, agent_signature};
use crate::commands::Context;
use crate::config::process_env;
use crate::error::CliError;
use crate::output::Output;

/// An SSH key that signs.
pub struct Signer {
    public: PublicKey,
    /// Where the key is, for messages.
    pub place: String,
    /// The private key. Without it the ssh agent signs.
    private: Option<SigningKey>,
}

impl Signer {
    fn read(path: &Path, prompt: &PassphrasePrompt) -> Result<Self, CliError> {
        let place = path.display().to_string();
        let pem = std::fs::read_to_string(path)
            .map(Zeroizing::new)
            .map_err(|error| CliError::io(format!("reading {place}"), error))?;
        let private = SigningKey::from_openssh(&pem, &place, prompt)?;
        Ok(Self {
            public: private.public_key().clone(),
            place,
            private: Some(private),
        })
    }

    /// Signs `message` and returns the armored signature.
    pub fn sign(&self, output: Output, message: &[u8]) -> Result<String, CliError> {
        match &self.private {
            Some(private) => Ok(private.sign(message)?),
            None => {
                let on_wait = || output.note("Waiting for your ssh agent to sign.");
                agent_signature(&self.public, message, on_wait)
                    .ok_or_else(|| CliError::failed("sign", "the ssh agent did not sign"))
            }
        }
    }
}

/// The key that signs for the GitHub user `from`. With `must` it asks for a passphrase when it has
/// to, and also takes a key that is not on the profile. Else there is only one when it needs no
/// question and recipients can check it.
pub fn find(
    ctx: &Context,
    identity: Option<&Path>,
    from: &str,
    must: bool,
) -> Result<Option<Signer>, CliError> {
    let files = identity.map_or_else(default_ssh_keys, |path| vec![resolve(ctx, path)]);
    let mut quiet: Vec<Signer> = files
        .iter()
        .filter_map(|path| Signer::read(path, &no_passphrase()).ok())
        .collect();
    if identity.is_none() {
        quiet.extend(agent_keys().into_iter().map(|public| Signer {
            public,
            place: "your ssh agent".to_owned(),
            private: None,
        }));
    }
    if quiet.is_empty() && !must {
        ctx.output
            .detail("not signed: there is no SSH key that needs no passphrase");
        return Ok(None);
    }
    let github = GitHub::from_env(&process_env);
    let listed = match github.ssh_keys(from) {
        Ok(lines) => Some(parse_keys(lines.iter().map(String::as_str)).keys),
        Err(error) => {
            ctx.output
                .detail(&format!("could not check your GitHub keys: {error}"));
            None
        }
    };
    let is_listed = |signer: &Signer| {
        let keys = listed.as_ref();
        keys.map(|keys| keys.contains(&signer.public))
    };
    let known = quiet.into_iter().find(|it| is_listed(it) == Some(true));
    if known.is_some() || !must {
        if known.is_none() {
            ctx.output.detail(&format!(
                "not signed: none of your SSH keys is on github.com/{from}.keys"
            ));
        }
        return Ok(known);
    }
    let path = identity
        .map(|path| resolve(ctx, path))
        .or_else(default_signing_key)
        .ok_or_else(|| CliError::Usage("pass -i <ssh key> to sign".into()))?;
    let signer = Signer::read(&path, &passphrase_prompt())?;
    if is_listed(&signer) == Some(false) {
        ctx.output.warn(&format!(
            "your signing key {} is not on github.com/{from}.keys, so recipients will see an \
             invalid signature",
            signer.public.fingerprint()
        ));
    }
    Ok(Some(signer))
}
