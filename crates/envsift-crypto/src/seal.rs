//! age encryption to public keys and decryption with identities.
//!
//! Output is the binary age format, so `age -d -i ~/.ssh/id_ed25519` can read it. Decryption also
//! accepts ASCII-armored age files.

use std::io::{Read, Write};

use age::DecryptError;
use age::armor::{ArmoredReader, ArmoredWriter, Format};
use age::secrecy::SecretString;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::identity::Identities;
use crate::keys::PublicKey;

/// First bytes of a binary age file.
pub const AGE_MAGIC: &[u8] = b"age-encryption.org/";
/// First line of an ASCII-armored age file.
pub const AGE_ARMOR_BEGIN: &[u8] = b"-----BEGIN AGE ENCRYPTED FILE-----";

/// Whether `bytes` look like an age file (binary or armored).
pub fn is_age(bytes: &[u8]) -> bool {
    let trimmed = trim_ascii_start(bytes);
    trimmed.starts_with(AGE_MAGIC) || trimmed.starts_with(AGE_ARMOR_BEGIN)
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// Encrypts `plaintext` to every key in `recipients`.
pub fn encrypt(recipients: &[PublicKey], plaintext: &[u8]) -> Result<Vec<u8>> {
    if recipients.is_empty() {
        return Err(Error::NoRecipients);
    }
    let boxed = recipients
        .iter()
        .map(PublicKey::to_recipient)
        .collect::<Result<Vec<_>>>()?;
    let encryptor = age::Encryptor::with_recipients(
        boxed
            .iter()
            .map(|recipient| &**recipient as &dyn age::Recipient),
    )
    .map_err(|error| Error::Encrypt(error.to_string()))?;
    let mut output = Vec::with_capacity(plaintext.len() + 256 * recipients.len());
    let mut writer = encryptor
        .wrap_output(&mut output)
        .map_err(|error| Error::Encrypt(error.to_string()))?;
    writer
        .write_all(plaintext)
        .map_err(|error| Error::Encrypt(error.to_string()))?;
    writer
        .finish()
        .map_err(|error| Error::Encrypt(error.to_string()))?;
    Ok(output)
}

/// Decrypts an age file with the first identity that matches.
pub fn decrypt(identities: &Identities, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if identities.is_empty() {
        return Err(Error::NoMatchingKey);
    }
    let reader = ArmoredReader::new(trim_ascii_start(ciphertext));
    let decryptor = age::Decryptor::new_buffered(reader).map_err(map_decrypt_error)?;
    if decryptor.is_scrypt() {
        return Err(Error::Decrypt(
            "passphrase-encrypted age files are not supported".into(),
        ));
    }
    let mut reader = decryptor
        .decrypt(identities.iter())
        .map_err(map_decrypt_error)?;
    let mut plaintext = Zeroizing::new(Vec::new());
    reader
        .read_to_end(&mut plaintext)
        .map_err(|error| Error::Decrypt(error.to_string()))?;
    Ok(plaintext)
}

/// Encrypts `plaintext` with a passphrase, as text that `age -d` reads too.
pub fn encrypt_with_passphrase(passphrase: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let failed = |error: std::io::Error| Error::Encrypt(error.to_string());
    let encryptor = age::Encryptor::with_user_passphrase(SecretString::from(passphrase.to_owned()));
    let armored =
        ArmoredWriter::wrap_output(Vec::new(), Format::AsciiArmor).map_err(failed)?;
    let mut writer = encryptor.wrap_output(armored).map_err(failed)?;
    writer.write_all(plaintext).map_err(failed)?;
    writer
        .finish()
        .and_then(ArmoredWriter::finish)
        .map_err(failed)
}

/// Whether `bytes` are an age file that a passphrase opens, and not a key.
pub fn needs_passphrase(bytes: &[u8]) -> bool {
    let reader = ArmoredReader::new(trim_ascii_start(bytes));
    age::Decryptor::new_buffered(reader).is_ok_and(|decryptor| decryptor.is_scrypt())
}

/// Decrypts what [`encrypt_with_passphrase`] or `age -p` made.
pub fn decrypt_with_passphrase(passphrase: &str, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let reader = ArmoredReader::new(trim_ascii_start(ciphertext));
    let decryptor = age::Decryptor::new_buffered(reader).map_err(map_decrypt_error)?;
    let identity = age::scrypt::Identity::new(SecretString::from(passphrase.to_owned()));
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|error| match error {
            DecryptError::DecryptionFailed => Error::Decrypt("wrong passphrase".into()),
            other => map_decrypt_error(other),
        })?;
    let mut plaintext = Zeroizing::new(Vec::new());
    reader
        .read_to_end(&mut plaintext)
        .map_err(|error| Error::Decrypt(error.to_string()))?;
    Ok(plaintext)
}

fn map_decrypt_error(error: DecryptError) -> Error {
    match error {
        DecryptError::NoMatchingKeys => Error::NoMatchingKey,
        DecryptError::KeyDecryptionFailed => Error::Decrypt(
            "could not unlock your SSH key (wrong passphrase, or no passphrase given; set \
             ENVSIFT_SSH_PASSPHRASE when there is no terminal)"
                .into(),
        ),
        other => Error::Decrypt(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use rand_chacha::ChaCha20Rng;
    use rand_core::SeedableRng;
    use ssh_key::LineEnding;
    use ssh_key::private::{Ed25519Keypair, RsaKeypair};

    use super::*;
    use crate::identity::{self, fixed_passphrase, no_passphrase};

    fn ed25519(seed: u8) -> ssh_key::PrivateKey {
        ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
    }

    fn public(key: &ssh_key::PrivateKey) -> PublicKey {
        PublicKey::parse(&key.public_key().to_openssh().unwrap()).unwrap()
    }

    fn identities_of(key: &ssh_key::PrivateKey) -> Identities {
        let pem = key.to_openssh(LineEnding::LF).unwrap();
        let mut identities = Identities::new();
        identities
            .add_text(&pem, "test key", &no_passphrase())
            .unwrap();
        identities
    }

    #[test]
    fn a_passphrase_opens_what_it_closed() {
        let sealed = encrypt_with_passphrase("correct horse battery", b"a secret").unwrap();
        assert!(sealed.starts_with(AGE_ARMOR_BEGIN) && needs_passphrase(&sealed));
        let opened = decrypt_with_passphrase("correct horse battery", &sealed).unwrap();
        assert_eq!(opened.as_slice(), b"a secret");
        let wrong = decrypt_with_passphrase("correct horse", &sealed).unwrap_err();
        assert!(wrong.to_string().contains("wrong passphrase"), "{wrong}");

        let for_a_key = encrypt(&[public(&ed25519(1))], b"a secret").unwrap();
        for other in [&for_a_key[..], b"a secret", b""] {
            assert!(!needs_passphrase(other));
        }
    }

    #[test]
    fn round_trips_to_ed25519_and_age_recipients() {
        let alice = ed25519(1);
        let bob = identity::generate();
        let recipients = vec![public(&alice), PublicKey::parse(&bob.public).unwrap()];
        let ciphertext = encrypt(&recipients, b"API_KEY=abc\n").unwrap();
        assert!(is_age(&ciphertext));

        let plaintext = decrypt(&identities_of(&alice), &ciphertext).unwrap();
        assert_eq!(plaintext.as_slice(), b"API_KEY=abc\n");

        let mut bob_ids = Identities::new();
        bob_ids
            .add_text(&identity::identity_file_text(&bob), "bob", &no_passphrase())
            .unwrap();
        assert_eq!(
            decrypt(&bob_ids, &ciphertext).unwrap().as_slice(),
            b"API_KEY=abc\n"
        );
    }

    #[test]
    fn other_keys_cannot_decrypt() {
        let ciphertext = encrypt(&[public(&ed25519(1))], b"secret").unwrap();
        let error = decrypt(&identities_of(&ed25519(2)), &ciphertext).unwrap_err();
        assert!(matches!(error, Error::NoMatchingKey));
        assert!(matches!(
            decrypt(&Identities::new(), &ciphertext),
            Err(Error::NoMatchingKey)
        ));
    }

    #[test]
    fn tampering_is_detected() {
        let alice = ed25519(1);
        let mut ciphertext = encrypt(&[public(&alice)], b"secret value").unwrap();
        let last = ciphertext.len() - 1;
        ciphertext[last] ^= 1;
        assert!(decrypt(&identities_of(&alice), &ciphertext).is_err());
    }

    #[test]
    fn unlocks_passphrase_protected_keys_once() {
        let mut rng = ChaCha20Rng::seed_from_u64(7);
        let key = ed25519(4);
        let locked = key.encrypt(&mut rng, "correct horse").unwrap();
        let pem = locked.to_openssh(LineEnding::LF).unwrap();
        let ciphertext = encrypt(&[public(&key)], b"TOKEN=1").unwrap();

        let mut identities = Identities::new();
        let prompt = fixed_passphrase(Zeroizing::new("correct horse".to_owned()));
        identities.add_text(&pem, "id_ed25519", &prompt).unwrap();
        assert_eq!(
            decrypt(&identities, &ciphertext).unwrap().as_slice(),
            b"TOKEN=1"
        );

        let mut wrong = Identities::new();
        let prompt = fixed_passphrase(Zeroizing::new("nope".to_owned()));
        wrong.add_text(&pem, "id_ed25519", &prompt).unwrap();
        let error = decrypt(&wrong, &ciphertext).unwrap_err();
        assert!(error.to_string().contains("passphrase"), "{error}");

        let mut missing = Identities::new();
        missing
            .add_text(&pem, "id_ed25519", &no_passphrase())
            .unwrap();
        assert!(decrypt(&missing, &ciphertext).is_err());
    }

    #[test]
    fn locked_keys_are_not_prompted_for_other_recipients() {
        let mut rng = ChaCha20Rng::seed_from_u64(8);
        let locked = ed25519(5).encrypt(&mut rng, "pw").unwrap();
        let pem = locked.to_openssh(LineEnding::LF).unwrap();
        let prompted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = prompted.clone();
        let prompt: identity::PassphrasePrompt = std::sync::Arc::new(move |_: &str| {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            None
        });
        let mut identities = Identities::new();
        identities.add_text(&pem, "id_ed25519", &prompt).unwrap();
        let ciphertext = encrypt(&[public(&ed25519(6))], b"x").unwrap();
        assert!(decrypt(&identities, &ciphertext).is_err());
        assert!(!prompted.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn round_trips_to_rsa_keys() {
        let mut rng = ChaCha20Rng::seed_from_u64(42);
        let keypair = RsaKeypair::random(&mut rng, 2048).unwrap();
        let key = ssh_key::PrivateKey::from(keypair);
        let ciphertext = encrypt(&[public(&key)], b"RSA=1").unwrap();
        let plaintext = decrypt(&identities_of(&key), &ciphertext).unwrap();
        assert_eq!(plaintext.as_slice(), b"RSA=1");
    }

    #[test]
    fn reads_armored_files() {
        let alice = ed25519(1);
        let binary = encrypt(&[public(&alice)], b"armored").unwrap();
        let mut armored = Vec::new();
        let mut writer =
            age::armor::ArmoredWriter::wrap_output(&mut armored, age::armor::Format::AsciiArmor)
                .unwrap();
        writer.write_all(&binary).unwrap();
        writer.finish().unwrap();
        assert!(is_age(&armored));
        let plaintext = decrypt(&identities_of(&alice), &armored).unwrap();
        assert_eq!(plaintext.as_slice(), b"armored");
    }

    #[test]
    fn rejects_empty_recipient_lists() {
        assert!(matches!(encrypt(&[], b"x"), Err(Error::NoRecipients)));
        assert!(!is_age(b"v1.abc.def"));
    }
}
