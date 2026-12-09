//! SSH signatures (OpenSSH SSHSIG) over payload bytes, in the `envsift` namespace.
//!
//! Signatures are compatible with `ssh-keygen -Y sign -n envsift` and
//! `ssh-keygen -Y verify -n envsift`.

use ssh_key::{HashAlg, LineEnding, SshSig};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::identity::PassphrasePrompt;
use crate::keys::PublicKey;

/// SSHSIG namespace used for every EnvSift signature.
pub const NAMESPACE: &str = "envsift";

/// A private key ready to sign.
#[derive(Clone)]
pub struct SigningKey {
    key: ssh_key::PrivateKey,
    public: PublicKey,
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningKey")
            .field("public", &self.public.fingerprint())
            .finish_non_exhaustive()
    }
}

impl SigningKey {
    /// Reads an OpenSSH private key, asking for its passphrase when it is protected.
    pub fn from_openssh(pem: &str, label: &str, prompt: &PassphrasePrompt) -> Result<Self> {
        let invalid = |reason: String| Error::InvalidIdentity {
            path: label.to_owned(),
            reason,
        };
        let mut key = ssh_key::PrivateKey::from_openssh(pem.trim())
            .map_err(|error| invalid(format!("not an OpenSSH private key ({error})")))?;
        if key.is_encrypted() {
            let passphrase: Zeroizing<String> = prompt(&format!("Passphrase for {label}: "))
                .ok_or_else(|| invalid("the key is protected by a passphrase".into()))?;
            key = key
                .decrypt(passphrase.as_bytes())
                .map_err(|_| invalid("wrong passphrase".into()))?;
        }
        let line = key
            .public_key()
            .to_openssh()
            .map_err(|error| invalid(error.to_string()))?;
        let public = PublicKey::parse(&line)
            .map_err(|_| invalid("only ssh-ed25519 and ssh-rsa keys can sign".into()))?;
        Ok(Self { key, public })
    }

    /// The public half.
    pub fn public_key(&self) -> &PublicKey {
        &self.public
    }

    /// Signs `message` and returns the armored signature (`-----BEGIN SSH SIGNATURE-----`).
    pub fn sign(&self, message: &[u8]) -> Result<String> {
        let signature = self
            .key
            .sign(NAMESPACE, HashAlg::Sha512, message)
            .map_err(|error| Error::Sign(error.to_string()))?;
        signature
            .to_pem(LineEnding::LF)
            .map_err(|error| Error::Sign(error.to_string()))
    }
}

/// Verifies an armored SSHSIG over `message` against `candidates`.
///
/// Returns the matching key, or `None` when no candidate made the signature. A malformed
/// signature or one from another namespace is an error.
pub fn verify<'a>(
    armored: &str,
    message: &[u8],
    candidates: &'a [PublicKey],
) -> Result<Option<&'a PublicKey>> {
    let signature = SshSig::from_pem(armored.trim())
        .map_err(|error| Error::InvalidSignature(error.to_string()))?;
    if signature.namespace() != NAMESPACE {
        return Err(Error::InvalidSignature(format!(
            "made for `{}`, not `{NAMESPACE}`",
            signature.namespace()
        )));
    }
    for candidate in candidates.iter().filter(|key| key.key_type().is_ssh()) {
        let Ok(public) = ssh_key::PublicKey::from_openssh(candidate.text()) else {
            continue;
        };
        if public.verify(NAMESPACE, message, &signature).is_ok() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use rand_chacha::ChaCha20Rng;
    use rand_core::SeedableRng;
    use ssh_key::private::Ed25519Keypair;

    use super::*;
    use crate::identity::{fixed_passphrase, no_passphrase};

    fn pem(seed: u8) -> Zeroizing<String> {
        let key = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
        key.to_openssh(LineEnding::LF).unwrap()
    }

    #[test]
    fn signs_and_verifies() {
        let signer = SigningKey::from_openssh(&pem(1), "id", &no_passphrase()).unwrap();
        let other = SigningKey::from_openssh(&pem(2), "id", &no_passphrase()).unwrap();
        let armored = signer.sign(b"payload").unwrap();
        assert!(armored.starts_with("-----BEGIN SSH SIGNATURE-----"));

        let candidates = vec![other.public_key().clone(), signer.public_key().clone()];
        let found = verify(&armored, b"payload", &candidates).unwrap();
        assert_eq!(found, Some(signer.public_key()));

        assert_eq!(verify(&armored, b"changed", &candidates).unwrap(), None);
        let only_other = vec![other.public_key().clone()];
        assert_eq!(verify(&armored, b"payload", &only_other).unwrap(), None);
        assert!(verify("garbage", b"payload", &candidates).is_err());
    }

    #[test]
    fn rejects_other_namespaces() {
        let key = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[3; 32]));
        let signature = key.sign("git", HashAlg::Sha512, b"payload").unwrap();
        let armored = signature.to_pem(LineEnding::LF).unwrap();
        let public = PublicKey::parse(&key.public_key().to_openssh().unwrap()).unwrap();
        assert!(verify(&armored, b"payload", &[public]).is_err());
    }

    #[test]
    fn unlocks_protected_signing_keys() {
        let mut rng = ChaCha20Rng::seed_from_u64(3);
        let key = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[4; 32]));
        let locked = key.encrypt(&mut rng, "pw").unwrap();
        let text = locked.to_openssh(LineEnding::LF).unwrap();

        assert!(SigningKey::from_openssh(&text, "id", &no_passphrase()).is_err());
        let wrong = fixed_passphrase(Zeroizing::new("nope".into()));
        assert!(SigningKey::from_openssh(&text, "id", &wrong).is_err());
        let right = fixed_passphrase(Zeroizing::new("pw".into()));
        let signer = SigningKey::from_openssh(&text, "id", &right).unwrap();
        assert!(signer.sign(b"x").is_ok());
    }
}
