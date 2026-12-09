//! Project name and package managers, from manifests and lockfiles.

use std::fs;
use std::path::Path;

/// Lockfiles and manifests, and the package manager each one means.
const PACKAGE_MANAGER_FILES: &[(&str, &str)] = &[
    ("pnpm-lock.yaml", "pnpm"),
    ("yarn.lock", "yarn"),
    ("package-lock.json", "npm"),
    ("bun.lock", "bun"),
    ("bun.lockb", "bun"),
    ("composer.json", "composer"),
    ("Gemfile", "bundler"),
    ("poetry.lock", "poetry"),
    ("uv.lock", "uv"),
    ("Pipfile", "pipenv"),
    ("requirements.txt", "pip"),
    ("go.mod", "go"),
    ("Cargo.toml", "cargo"),
    ("mix.exs", "mix"),
];

/// Lockfiles of JavaScript package managers.
const JS_LOCKFILES: &[&str] = &[
    "pnpm-lock.yaml",
    "yarn.lock",
    "package-lock.json",
    "bun.lock",
    "bun.lockb",
];

/// Name of the project at `root`: from `package.json`, `composer.json`, `Cargo.toml`,
/// `pyproject.toml` or `go.mod`, else the folder name.
pub fn name(root: &Path) -> String {
    let read = |file: &str| fs::read_to_string(root.join(file)).ok();
    let from_json = |file: &str| {
        let json: serde_json::Value = serde_json::from_str(&read(file)?).ok()?;
        let name = json.get("name")?.as_str()?.trim();
        (!name.is_empty()).then(|| name.to_owned())
    };
    from_json("package.json")
        .or_else(|| from_json("composer.json"))
        .or_else(|| read("Cargo.toml").as_deref().and_then(toml_name))
        .or_else(|| read("pyproject.toml").as_deref().and_then(toml_name))
        .or_else(|| read("go.mod").as_deref().and_then(go_module_name))
        .unwrap_or_else(|| folder_name(root))
}

/// Package managers used by the project, sorted.
pub fn package_managers(root: &Path) -> Vec<String> {
    let mut managers: Vec<String> = PACKAGE_MANAGER_FILES
        .iter()
        .filter(|(file, _)| root.join(file).is_file())
        .map(|(_, manager)| (*manager).to_owned())
        .collect();
    let has_lockfile = JS_LOCKFILES.iter().any(|file| root.join(file).is_file());
    if root.join("package.json").is_file() && !has_lockfile {
        managers.push("npm".to_owned());
    }
    managers.sort();
    managers.dedup();
    managers
}

/// `name = "..."` in the `[package]`, `[project]` or `[tool.poetry]` table of a TOML file.
fn toml_name(text: &str) -> Option<String> {
    let mut in_table = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_table = matches!(line, "[package]" | "[project]" | "[tool.poetry]");
            continue;
        }
        let Some(value) = line.strip_prefix("name") else {
            continue;
        };
        let Some(value) = value.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        if in_table && !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

/// Last segment of the `module` path in `go.mod`.
fn go_module_name(text: &str) -> Option<String> {
    let module = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("module "))?;
    let last = module.trim().rsplit('/').next()?;
    (!last.is_empty()).then(|| last.to_owned())
}

fn folder_name(root: &Path) -> String {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    match canonical.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => "project".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        fs::write(root.join(path), text).unwrap();
    }

    #[test]
    fn names_projects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("my-folder");
        fs::create_dir(&root).unwrap();
        assert_eq!(name(&root), "my-folder");

        write(&root, "go.mod", "module github.com/acme/api\n\ngo 1.22\n");
        assert_eq!(name(&root), "api");
        let pyproject = "[build-system]\nname = \"wrong\"\n[project]\nname = \"py-app\"\n";
        write(&root, "pyproject.toml", pyproject);
        assert_eq!(name(&root), "py-app");
        write(&root, "package.json", r#"{"name": "web-app"}"#);
        assert_eq!(name(&root), "web-app");
    }

    #[test]
    fn lists_package_managers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(package_managers(root), Vec::<String>::new());
        write(root, "package.json", "{}");
        assert_eq!(package_managers(root), ["npm"]);
        write(root, "pnpm-lock.yaml", "");
        write(root, "go.mod", "module x\n");
        assert_eq!(package_managers(root), ["go", "pnpm"]);
    }
}
