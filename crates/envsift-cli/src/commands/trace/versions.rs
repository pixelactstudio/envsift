//! Installed package versions, read from the folders packages were seen in.

use std::fs;
use std::path::Path;

use envsift_core::trace::{Access, Runtime};

/// The version of the package behind `access`, when it can be told from its file.
pub fn find(root: &Path, access: &Access) -> Option<String> {
    // An env file the package opened has no code location: try where npm would put it.
    let usual = format!("node_modules/{}/", access.package);
    let file = access.file.as_deref().unwrap_or(&usual);
    match access.runtime {
        Runtime::Node => node(root, &access.package, file),
        Runtime::Deno => node(root, &access.package, file).or_else(|| deno(&access.package, file)),
        Runtime::Python => python(root, &access.package, file),
        Runtime::Native | Runtime::Bun => None,
    }
}

/// Deno keeps packages in folders named by version: `.../<name>/<version>/`, in its cache and on
/// `jsr.io`.
fn deno(package: &str, file: &str) -> Option<String> {
    let folder = format!("/{package}/");
    let (_, rest) = file.rsplit_once(&folder)?;
    let version = rest.split('/').next()?;
    let numbered = version.starts_with(|c: char| c.is_ascii_digit());
    numbered.then(|| version.to_owned())
}

/// From the `package.json` of the `node_modules` folder the file is in.
fn node(root: &Path, package: &str, file: &str) -> Option<String> {
    let folder = format!("node_modules/{package}/");
    let end = file.rfind(&folder)? + folder.len();
    let manifest = root.join(&file[..end]).join("package.json");
    let text = fs::read_to_string(manifest).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    manifest["version"].as_str().map(str::to_owned)
}

/// From the name of the `*.dist-info` folder next to the package.
fn python(root: &Path, package: &str, file: &str) -> Option<String> {
    let end = ["site-packages/", "dist-packages/"]
        .iter()
        .find_map(|folder| file.rfind(folder).map(|start| start + folder.len()))?;
    let wanted = normalize(package);
    let entries = fs::read_dir(root.join(&file[..end])).ok()?;
    entries.filter_map(Result::ok).find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let (dist, version) = name.strip_suffix(".dist-info")?.rsplit_once('-')?;
        (normalize(dist) == wanted).then(|| version.to_owned())
    })
}

/// Python package names ignore case, and treat `-`, `_` and `.` alike.
fn normalize(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '.'], "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(runtime: Runtime, package: &str, file: &str) -> Access {
        Access {
            package: package.to_owned(),
            runtime,
            variable: None,
            env_file: None,
            program: None,
            unexpected: true,
            count: 1,
            file: Some(file.to_owned()),
            line: Some(1),
            version: None,
        }
    }

    #[test]
    fn reads_versions_from_denos_folders() {
        let jsr = "https://jsr.io/@std/dotenv/0.225.8/mod.ts";
        assert_eq!(deno("@std/dotenv", jsr).as_deref(), Some("0.225.8"));
        let cached = "/c/deno/npm/registry.npmjs.org/debug/4.4.3/src/node.js";
        assert_eq!(deno("debug", cached).as_deref(), Some("4.4.3"));
        assert_eq!(deno("debug", "/p/node_modules/debug/src/node.js"), None);
    }

    #[test]
    fn reads_npm_and_python_versions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let folder = "node_modules/.pnpm/@scope+pkg@1.2.3/node_modules/@scope/pkg";
        fs::create_dir_all(root.join(folder)).unwrap();
        let manifest = r#"{"version":"1.2.3"}"#;
        fs::write(root.join(folder).join("package.json"), manifest).unwrap();
        let info = "venv/lib/site-packages/Some_Pkg-4.5.dist-info";
        fs::create_dir_all(root.join(info)).unwrap();

        let file = format!("{folder}/lib/index.js");
        let found = find(root, &access(Runtime::Node, "@scope/pkg", &file));
        assert_eq!(found.as_deref(), Some("1.2.3"));
        let file = "venv/lib/site-packages/some_pkg/main.py";
        let found = find(root, &access(Runtime::Python, "some-pkg", file));
        assert_eq!(found.as_deref(), Some("4.5"));
        let missing = access(Runtime::Node, "absent", "node_modules/absent/a.js");
        assert_eq!(find(root, &missing), None);
        let opened = Access {
            file: None,
            ..access(Runtime::Node, "plain", "")
        };
        fs::create_dir_all(root.join("node_modules/plain")).unwrap();
        fs::write(root.join("node_modules/plain/package.json"), manifest).unwrap();
        assert_eq!(find(root, &opened).as_deref(), Some("1.2.3"));
    }
}
