//! Code that an app runs although no manifest says so.
//!
//! In a monorepo code can import every package next to it, also one that its own manifest does not
//! name, and a package can have others in its folder: `@acme/features/auth/login` is a file of the
//! package in `features/auth`. So the imports decide, besides the manifests. They are followed file
//! by file: an app that takes one helper from a large package does not run the rest of it.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::{package_of, positions};
use crate::workspace::{Workspace, folder_of, resolve};

/// Ends of files with code that can be imported without them.
const CODE: &[&str] = &[
    "astro", "cjs", "cts", "js", "jsx", "mjs", "mts", "svelte", "ts", "tsx", "vue",
];

/// Ends of files that hold no code.
const ASSETS: &[&str] = &[
    "css", "html", "jpg", "json", "less", "md", "png", "sass", "scss", "svg", "txt", "wasm",
];

/// The code of libraries that apps import. What the manifest of an app names is not in here.
#[derive(Debug, Clone, Default)]
pub(super) struct Imported {
    /// For each file the apps that run it, as positions in the workspace.
    pub files: HashMap<String, BTreeSet<usize>>,
    /// An app and a library of which it runs at least one file.
    pub packages: BTreeSet<(usize, usize)>,
}

/// A file of a package, or all of its files when nobody can tell where an import leads.
type Spot<'a> = (usize, Option<&'a str>);

/// Follows the imports from the code of every app, through libraries. Not into other apps: code
/// takes only a type or a helper from them, and does not run them.
pub(super) fn follow(
    workspace: &Workspace,
    files: &[String],
    imports: &[(String, String)],
) -> Imported {
    let apps = &workspace.apps;
    let search = Search::new(workspace, files);
    let mut links: HashMap<&str, Vec<Spot<'_>>> = HashMap::new();
    for (file, import) in imports {
        let from = package_of(&search.positions, file);
        if let Some(spot) = search.find(from, file, import) {
            if spot.0 == from || !apps[spot.0].is_app {
                links.entry(file).or_default().push(spot);
            }
        }
    }
    let mut inside: HashMap<usize, Vec<Spot<'_>>> = HashMap::new();
    for file in files {
        let package = package_of(&search.positions, file);
        let spots = inside.entry(package).or_default();
        spots.push((package, Some(file.as_str())));
    }

    let mut imported = Imported::default();
    for (position, app) in apps.iter().enumerate().filter(|(_, app)| app.is_app) {
        let mut seen = HashSet::new();
        let mut open: Vec<Spot<'_>> = vec![(position, None)];
        while let Some(spot) = open.pop() {
            if seen.insert(spot) {
                let next = match spot {
                    (_, Some(file)) => links.get(file),
                    (package, None) => inside.get(&package),
                };
                open.extend(next.into_iter().flatten());
            }
        }
        for (package, file) in seen {
            // The root is no library, and the manifest already has the others.
            if package == position || package == 0 || app.uses.contains(&apps[package].dir) {
                continue;
            }
            imported.packages.insert((position, package));
            if let Some(file) = file {
                let runs_it = imported.files.entry(file.to_owned()).or_default();
                runs_it.insert(position);
            }
        }
    }
    imported
}

/// Finds the files that imports mean.
struct Search<'a> {
    positions: HashMap<&'a str, usize>,
    /// The folder of each npm package by its name.
    folders: HashMap<&'a str, &'a str>,
    /// Every file by its path, those with code also by the path without its end.
    files: HashMap<&'a str, &'a str>,
}

impl<'a> Search<'a> {
    fn new(workspace: &'a Workspace, files: &'a [String]) -> Self {
        let apps = &workspace.apps;
        let is_npm = |dir: &str| workspace.root.join(dir).join("package.json").is_file();
        let named = apps
            .iter()
            .filter(|app| !app.dir.is_empty() && is_npm(&app.dir));
        let mut known: HashMap<&str, &str> = HashMap::new();
        for file in files {
            known.entry(without_end(file)).or_insert(file);
        }
        known.extend(files.iter().map(|file| (file.as_str(), file.as_str())));
        Self {
            positions: positions(apps),
            folders: named
                .map(|app| (app.name.as_str(), app.dir.as_str()))
                .collect(),
            files: known,
        }
    }

    /// Where `import` in `file` of the package `from` leads. `None` when that is outside of the
    /// repository, a package from a registry or no code.
    fn find(&self, from: usize, file: &str, import: &str) -> Option<Spot<'a>> {
        if import.starts_with('.') {
            let found = self.file(&resolve(folder_of(file), import)?)?;
            return Some((package_of(&self.positions, found), Some(found)));
        }
        // `~/lib/a`: only the config of the package knows which file this is.
        if import.starts_with(['~', '#']) || import.starts_with("@/") {
            return Some((from, None));
        }
        let slashes = if import.starts_with('@') { 2 } else { 1 };
        let end = import.match_indices('/').nth(slashes - 1);
        let (name, rest) = import.split_at(end.map_or(import.len(), |(at, _)| at));
        let folder = self.folders.get(name)?;
        let end = rest.rsplit_once('.').map_or("", |(_, end)| end);
        if ASSETS.contains(&end) {
            return None;
        }
        let path = resolve(folder, rest)?;
        let source = resolve(folder, &format!("src/{rest}"))?;
        let found = self.file(&path).or_else(|| self.file(&source));
        // The package itself can be the target, so there has to be something below it.
        let below = format!("{path}/index");
        let package = package_of(&self.positions, found.unwrap_or(&below));
        Some((package, found))
    }

    /// The file at `path`, which may lack its end or be a folder with an index. Code can also name
    /// the file that it becomes: `./a.js` for `a.ts`.
    fn file(&self, path: &str) -> Option<&'a str> {
        let index = format!("{path}/index");
        let mut paths = [path, without_end(path), &index].into_iter();
        paths.find_map(|path| self.files.get(path).copied())
    }
}

/// `src/a` for `src/a.ts`. Other files keep their end.
fn without_end(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((start, end)) if CODE.contains(&end) => start,
        _ => path,
    }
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
            (
                "apps/api/package.json",
                r#"{"name": "@acme/api", "scripts": {"start": "node main.js"}}"#,
            ),
            (
                "apps/api/main.ts",
                "import { page } from \"@acme/web/page\";\nimport \"@acme/built\";\n\
                 import \"@acme/types/style.css\";\nprocess.env.API_KEY;\n",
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
            // The package runs in an app, this file does not.
            ("packages/emails/preview.ts", "process.env.PREVIEW_KEY;\n"),
            // Nobody can tell which file an import from a package that has to be built means.
            ("packages/built/package.json", r#"{"name": "@acme/built"}"#),
            ("packages/built/lib/main.ts", "process.env.BUILT_KEY;\n"),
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
        assert_eq!(readers("BUILT_KEY"), ["apps/api"]);
        assert_eq!(readers("PREVIEW_KEY"), ["packages/emails"]);
    }
}
