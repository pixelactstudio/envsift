//! Embeds the single-file report UI into the binary.
//!
//! `packages/report-ui` builds `dist/report.html`. When it is missing (a plain `cargo build`),
//! a small fallback page is embedded instead and Cargo prints a warning.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const FALLBACK_PAGE: &str = include_str!("assets/report-fallback.html");

fn main() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bundled = manifest_dir.join("../../packages/report-ui/dist/report.html");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/report-fallback.html");
    println!("cargo:rerun-if-changed={}", bundled.display());

    let (page, source) = if let Ok(page) = fs::read_to_string(&bundled) {
        (page, "bundled")
    } else {
        println!(
            "cargo:warning=packages/report-ui/dist/report.html not found; embedding the fallback \
             report page. Build @envsift/report-ui first for the full report UI."
        );
        (FALLBACK_PAGE.to_owned(), "fallback")
    };

    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        panic!("Cargo did not set OUT_DIR for the build script");
    };
    if let Err(error) = fs::write(out_dir.join("report.html"), page) {
        panic!("could not write the embedded report page: {error}");
    }
    println!("cargo:rustc-env=ENVSIFT_REPORT_UI={source}");
}
