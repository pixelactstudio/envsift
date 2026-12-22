//! Core engine for EnvSift: parse `.env` files, classify values without exposing them, scan
//! projects for env var usages and build the report model shared with the website.
//!
//! Shared data (secret rules, framework rules, known variables, the report schema) lives in
//! `packages/rules` and is embedded at compile time, so Rust and TypeScript read the same files.
//!
//! The main entry points:
//!
//! - [`parser::parse`] parses `.env` text the way dotenv does, exactly like `@envsift/core`;
//!   [`writer::format_entry`] writes a line it reads back unchanged.
//! - [`loader::values`] gives the values that a program gets from its env file loader.
//! - [`workspace::Workspace::discover`] finds the apps of a repository and the env files each one
//!   loads.
//! - [`inventory::Inventory::read`] joins that with the code: who reads, sets and documents each
//!   variable, app by app.
//! - [`rules::rules`] returns the compiled secret rules; [`rules::detect_secrets`] finds secrets in
//!   free text and [`rules::detect_named`] classifies the value of a named variable.
//! - [`shape::shape`] describes a value (kind, provider, length, host, expiry) without the value.
//! - [`fingerprint::Fingerprinter`] makes salted fingerprints that only compare within one report.
//! - [`scanner::scan`] finds every env var mention in a project; [`scanner::scan_source`] does the
//!   same for one file.
//! - [`turbo::Turbo::read`] tells which variables `turbo.json` lists for each package.
//! - [`envfiles::discover`] finds and parses the project's env files.
//! - [`frameworks::detect`] and [`frameworks::resolve`] explain which env file wins for a variable.
//! - [`report::ReportBuilder`] builds the report (names, shapes and fingerprints only).
//! - [`redact::mask`] shortens a value for display, for example `sk_l••••9F2`.
//! - [`quote::quote_name`] makes a file, folder or variable name safe in a command people copy.
//! - [`schema::parse`] reads `.env.example` decorators; [`compose::parse`] reads compose services
//!   and [`compose::propose`] suggests local connection values from them.
//! - [`needs::find`] tells which variables the code needs to start.
//! - [`scrub::Scrubber`] replaces secret values and their encodings in streamed output.
//!
//! No function in this crate sends data anywhere, and nothing it returns for display or for a
//! report contains a full value.

#![forbid(unsafe_code)]

pub mod automatic;
mod comments;
pub mod compose;
pub mod envfiles;
pub mod findings;
pub mod fingerprint;
pub mod frameworks;
pub mod git;
pub mod inventory;
pub mod loader;
pub mod needs;
pub mod parser;
pub mod project;
pub mod quote;
pub mod redact;
pub mod report;
pub mod rules;
pub mod scanner;
pub mod schema;
pub mod scrub;
pub mod shape;
pub mod suggest;
mod text;
pub mod time;
pub mod trace;
mod tree;
pub mod turbo;
pub mod workspace;
pub mod writer;
