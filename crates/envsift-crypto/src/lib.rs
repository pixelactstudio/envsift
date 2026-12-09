//! Cryptography for EnvSift: encrypt env files to GitHub users' SSH keys (age format), sign
//! payloads with SSH keys, and keep team secrets in committed, encrypted env files.
//!
//! Secret values only leave the machine inside encrypted payloads the user creates.
//!
//! - [`keys`]: public keys (ssh-ed25519, ssh-rsa, age X25519) and their fingerprints.
//! - [`github`]: look up a user's keys on GitHub (SSH keys and an `envsift.pub` gist).
//! - [`identity`]: private keys that decrypt (OpenSSH keys, envsift age identities).
//! - [`seal`]: age encryption and decryption.
//! - [`sign`]: SSHSIG signatures in the `envsift` namespace.
//! - [`send`]: the link and file format of `envsift send`.
//! - [`team`]: team mode files and the per-environment data key envelope.
//! - [`dotenv`]: a small `.env` reader and writer for the values this crate handles.

pub mod dotenv;
pub mod encoding;
pub mod error;
pub mod github;
pub mod identity;
pub mod keys;
pub mod seal;
pub mod send;
pub mod sign;
pub mod team;
pub mod time;

pub use error::{Error, Result};
