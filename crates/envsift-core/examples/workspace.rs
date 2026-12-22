//! Prints the apps of a repository, the env files each one loads and which file every variable
//! comes from. Names only, never values.
//!
//! `cargo run -p envsift-core --example workspace -- some/folder`

use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

use envsift_core::workspace::Workspace;

fn main() -> Result<(), Box<dyn Error>> {
    let folder = std::env::args_os().nth(1).unwrap_or_else(|| ".".into());
    let folder = PathBuf::from(folder);
    let start = Instant::now();
    let workspace = Workspace::discover(&folder)?;
    let took = start.elapsed();

    println!("root {}", workspace.root.display());
    println!("kind {:?}, found in {took:.1?}", workspace.kind);
    match workspace.app_at(&folder) {
        Some(app) => println!("this folder belongs to {}", label(&app.dir)),
        None => println!("this folder is above every app"),
    }
    println!("\n{} env files", workspace.env_files.len());
    for file in &workspace.env_files {
        let link = file.link_to.as_deref().unwrap_or_default();
        println!("  {} [{}] {link}", file.path, file.environment);
    }

    for app in &workspace.apps {
        let kind = if app.is_app { "app" } else { "library" };
        let framework = app
            .framework
            .map_or("no framework", |found| found.name.as_str());
        println!("\n{} ({kind}, {framework}) {}", label(&app.dir), app.name);
        println!("  uses {}", app.uses.join(" "));
        println!("  template {}", app.example.as_deref().unwrap_or("none"));
        for file in &app.env_files {
            let link = file.link_to.as_deref().unwrap_or_default();
            println!("  loads {} because of {:?} {link}", file.path, file.reason);
        }
        for variable in workspace.variables_of(app, None) {
            let hidden: Vec<&str> = variable
                .overridden
                .iter()
                .map(|file| file.path.as_str())
                .collect();
            println!(
                "    {} from {}:{} {}",
                variable.entry.key,
                variable.file.path,
                variable.entry.line,
                hidden.join(" ")
            );
        }
    }
    Ok(())
}

fn label(dir: &str) -> &str {
    if dir.is_empty() { "(root)" } else { dir }
}
