//! Core engine for EnvSift: parse `.env` files, classify values without exposing them, scan
//! projects for env var usages and build the report model shared with the website.
//!
//! Shared data (secret rules, framework rules, known variables, the report schema) lives in
//! `packages/rules` and is embedded at compile time, so Rust and TypeScript read the same files.

pub mod fingerprint;
pub mod frameworks;
pub mod parser;
pub mod report;
pub mod rules;
pub mod scanner;
pub mod shape;
pub mod trace;
