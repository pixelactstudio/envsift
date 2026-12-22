//! Packages that an app uses although no manifest says so.
//!
//! In a monorepo code can import every package next to it, also one that its own manifest does not
//! name, and a package can have others in its folder: `@acme/features/auth/login` is a file of the
//! package in `features/auth`. So the code decides, besides the manifests.

use std::collections::{BTreeSet, HashMap};

use super::{package_of, positions};
use crate::workspace::{Workspace, folder_of, resolve};

/// Adds to `uses` of every app and package the libraries that its code imports, also through
/// others. Apps do not count: code takes only a type or a helper from them, and does not run them.
pub(super) fn follow(workspace: &mut Workspace, imports: &[(String, String)]) {
    let apps = &workspace.apps;
    let positions = positions(apps);
    let is_npm = |dir: &str| workspace.root.join(dir).join("package.json").is_file();
    let named = apps
        .iter()
        .filter(|app| !app.dir.is_empty() && is_npm(&app.dir));
    let folders: HashMap<&str, &str> = named
        .map(|app| (app.name.as_str(), app.dir.as_str()))
        .collect();

    // For each package what it uses itself: the manifest has the first ones.
    let mut direct: Vec<BTreeSet<usize>> = apps
        .iter()
        .map(|app| {
            let dirs = app.uses.iter();
            dirs.filter_map(|dir| positions.get(dir.as_str()).copied())
                .collect()
        })
        .collect();
    let mut is_new = false;
    for (file, import) in imports {
        let Some(target) = target(&folders, file, import) else {
            continue;
        };
        let from = package_of(&positions, file);
        // The package itself can be the target, so there has to be something below it.
        let to = package_of(&positions, &format!("{target}/index"));
        if to != from && to != 0 && !apps[to].is_app {
            is_new |= direct[from].insert(to);
        }
    }
    if !is_new {
        return;
    }

    let uses: Vec<Vec<String>> = (0..apps.len())
        .map(|app| {
            let mut found = BTreeSet::new();
            let mut open = vec![app];
            while let Some(package) = open.pop() {
                open.extend(direct[package].iter().filter(|it| found.insert(**it)));
            }
            found.remove(&app);
            let found = found.into_iter();
            found.map(|package| apps[package].dir.clone()).collect()
        })
        .collect();
    for (app, uses) in workspace.apps.iter_mut().zip(uses) {
        app.uses = uses;
    }
}

/// The file or folder that `import` in `file` means, relative to the root. `None` when it is
/// outside of the repository or a package from a registry.
fn target(folders: &HashMap<&str, &str>, file: &str, import: &str) -> Option<String> {
    if import.starts_with('.') {
        return resolve(folder_of(file), import);
    }
    let slashes = if import.starts_with('@') { 2 } else { 1 };
    let end = import.match_indices('/').nth(slashes - 1);
    let (name, rest) = import.split_at(end.map_or(import.len(), |(at, _)| at));
    resolve(folders.get(name)?, rest)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::inventory::Inventory;

    #[test]
    fn follows_imports_that_no_manifest_names() {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            (
                "package.json",
                r#"{"name": "acme", "workspaces": ["apps/*", "packages/**"]}"#,
            ),
            (
                "apps/web/package.json",
                r#"{"name": "@acme/web", "scripts": {"start": "next start"},
                    "dependencies": {"next": "15", "@acme/features": "*"}}"#,
            ),
            (
                "apps/web/page.ts",
                "import { login } from \"@acme/features/auth/login\";\n",
            ),
            ("apps/api/package.json", r#"{"name": "@acme/api"}"#),
            (
                "apps/api/main.ts",
                "import { page } from \"@acme/web/page\";\nprocess.env.API_KEY;\n",
            ),
            (
                "packages/features/package.json",
                r#"{"name": "@acme/features"}"#,
            ),
            // The package in the folder of another one has a name that nobody uses.
            (
                "packages/features/auth/package.json",
                r#"{"name": "@acme/feature-auth"}"#,
            ),
            (
                "packages/features/auth/login.ts",
                "import { send } from \"@acme/emails\";\nprocess.env.LOGIN_KEY;\n",
            ),
            (
                "packages/emails/package.json",
                r#"{"name": "@acme/emails"}"#,
            ),
            ("packages/emails/index.ts", "process.env.MAIL_KEY;\n"),
            ("packages/types/package.json", r#"{"name": "@acme/types"}"#),
            ("packages/types/index.ts", "process.env.TYPES_KEY;\n"),
            (
                "packages/emails/types.ts",
                "import type { A } from \"@acme/types\";\n",
            ),
            (
                "packages/emails/index.test.ts",
                "import { b } from \"../types\";\n",
            ),
        ];
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let inventory = Inventory::read(dir.path()).unwrap();
        let readers = |name: &str| -> Vec<&str> {
            let readers = inventory.readers(name).into_iter();
            readers.map(|reader| reader.app.dir.as_str()).collect()
        };
        assert_eq!(readers("LOGIN_KEY"), ["apps/web"]);
        assert_eq!(readers("MAIL_KEY"), ["apps/web"]);
        // Only a type and a test, so no app runs the code.
        assert_eq!(readers("TYPES_KEY"), ["packages/types"]);
        assert_eq!(readers("API_KEY"), ["apps/api"]);
    }
}
