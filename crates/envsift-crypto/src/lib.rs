//! Cryptography for EnvSift: encrypt env files to GitHub users' SSH keys (age format), sign
//! payloads with SSH keys, and keep team secrets in committed, encrypted env files.
//!
//! Secret values only leave the machine inside encrypted payloads the user creates.

pub mod github;
pub mod send;
pub mod sign;
pub mod team;
