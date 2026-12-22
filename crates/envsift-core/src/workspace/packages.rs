//! Finds the apps and packages of a repository from their manifests.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde_json::Value;

use super::loads;
use super::{App, Files, ancestors, contains, file_name, folder_of, join, read_small};
use crate::compose::COMPOSE_FILES;
use crate::envfiles::{EnvFile, main_example};
use crate::frameworks::{self, Framework, NPM_SECTIONS, frameworks};
use crate::project;

/// Files that make a folder a package.
pub(super) const MANIFESTS: &[&str] = &[
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "Pipfile",
    "manage.py",
    "go.mod",
    "Cargo.toml",
    "composer.json",
    "Gemfile",
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// Manifests a library has too. The others only make a package together with an app or env files.
const LIBRARY_MANIFESTS: &[&str] = &[
    "package.json",
    "pyproject.toml",
    "go.mod",
    "Cargo.toml",
    "composer.json",
];

/// Files that tell an app from a library, besides the config files of frameworks.
pub(super) const APP_FILES: &[&str] = &[
    "Dockerfile",
    "index.html",
    "main.go",
    "main.rs",
    "app.py",
    "main.py",
    "wsgi.py",
    "asgi.py",
    "config.ru",
    "index.php",
];

/// Where Python, Go, Rust, PHP and Ruby apps start.
const ENTRY_FILES: &[(&[&str], &[&str])] = &[
    (
        &["pyproject.toml", "requirements.txt", "Pipfile", "manage.py"],
        &[
            "manage.py",
            "app.py",
            "main.py",
            "wsgi.py",
            "asgi.py",
            "app/main.py",
            "src/main.py",
        ],
    ),
    (&["go.mod"], &["main.go"]),
    (&["Cargo.toml"], &["src/main.rs"]),
    (&["composer.json"], &["artisan", "public/index.php"]),
    (&["Gemfile"], &["config/application.rb", "config.ru"]),
];

/// Fields of a `package.json` that other packages import from.
const LIBRARY_FIELDS: &[&str] = &["exports", "module", "types", "bin"];

/// Folders whose packages are material for something else, not part of the project.
const SAMPLE_FOLDERS: &[&str] = &[
    "fixtures",
    "fixture",
    "__fixtures__",
    "templates",
    "template",
    "test",
    "tests",
    "__tests__",
    "testdata",
];

/// Every app and package, sorted by folder.
pub(super) fn read(root: &Path, files: &Files, env_files: &[EnvFile]) -> Vec<App> {
    let mut manifests: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    manifests.insert("", Vec::new());
    for path in &files.known {
        if MANIFESTS.contains(&file_name(path)) {
            let names = manifests.entry(folder_of(path)).or_default();
            names.push(file_name(path));
        }
    }

    let mut packages: Vec<Package<'_>> = manifests
        .into_iter()
        .map(|(dir, manifests)| Package::read(root, dir, manifests))
        .collect();
    for package in &mut packages {
        package.is_app = package.looks_like_an_app(files);
    }
    packages.retain(|package| package.is_part_of_the_project(env_files));
    if let [only] = packages.as_mut_slice() {
        only.is_app = true;
    }

    let dirs: Vec<&str> = packages.iter().map(|package| package.dir).collect();
    let by_name: HashMap<&str, &Package<'_>> = packages
        .iter()
        .filter(|package| package.json.is_some())
        .map(|package| (package.name.as_str(), package))
        .collect();
    let mut loads = loads::from_code(&files.loaders, &dirs);
    let shared = packages
        .first()
        .map(|top| loads::from_shared_scripts(&top.scripts()))
        .unwrap_or_default();
    packages
        .iter()
        .map(|package| {
            let frameworks = package.frameworks(root, files);
            let mut all = loads::from_scripts(package.dir, &package.scripts(), package.is_app);
            if !package.dir.is_empty() && package.json.is_some() {
                all.extend(shared.iter().cloned());
            }
            all.extend(loads.remove(package.dir).unwrap_or_default());
            App {
                name: package.name.clone(),
                dir: package.dir.to_owned(),
                framework: frameworks
                    .iter()
                    .copied()
                    .find(|framework| !framework.load_order.is_empty())
                    .or_else(|| frameworks.first().copied()),
                is_app: package.is_app,
                uses: used_packages(package, &by_name),
                env_files: Vec::new(),
                example: example_for(package.dir, env_files),
                frameworks,
                loads: all,
            }
        })
        .collect()
}

struct Package<'a> {
    dir: &'a str,
    name: String,
    manifests: Vec<&'a str>,
    json: Option<Value>,
    is_app: bool,
}

impl<'a> Package<'a> {
    fn read(root: &Path, dir: &'a str, manifests: Vec<&'a str>) -> Self {
        let folder = root.join(dir);
        let json = manifests
            .contains(&"package.json")
            .then(|| read_small(&folder.join("package.json")))
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let name = json
            .as_ref()
            .and_then(|json| json.get("name")?.as_str())
            .filter(|name| !name.trim().is_empty())
            .map_or_else(|| project::name(&folder), str::to_owned);
        Self {
            dir,
            name,
            manifests,
            json,
            is_app: false,
        }
    }

    /// Whether the package has a file, given relative to its folder.
    fn has(&self, files: &Files, file: &str) -> bool {
        files.known.contains(&join(self.dir, file))
    }

    fn has_field(&self, name: &str) -> bool {
        let json = self.json.as_ref();
        json.is_some_and(|json| json.get(name).is_some())
    }

    fn has_only_compose(&self) -> bool {
        let mut manifests = self.manifests.iter();
        manifests.all(|name| COMPOSE_FILES.contains(name))
    }

    fn looks_like_an_app(&self, files: &Files) -> bool {
        if self.has_only_compose() {
            return !self.manifests.is_empty();
        }
        let is_entry = |(manifests, entries): &(&[&str], &[&str])| {
            manifests.iter().any(|name| self.manifests.contains(name))
                && entries.iter().any(|entry| self.has(files, entry))
        };
        // `cmd/server/main.go`
        let commands = join(self.dir, "cmd");
        let has_command = self.manifests.contains(&"go.mod")
            && files
                .known
                .iter()
                .any(|path| contains(&commands, path) && file_name(path) == "main.go");
        // The Dockerfile at the root is often for one of the packages below it.
        let has_image = !self.dir.is_empty() && self.has(files, "Dockerfile");
        ENTRY_FILES.iter().any(is_entry) || has_command || has_image || self.is_js_app(files)
    }

    fn is_js_app(&self, files: &Files) -> bool {
        if self.json.is_none() {
            return false;
        }
        let is_library = LIBRARY_FIELDS.iter().any(|field| self.has_field(field));
        let in_apps = self.dir.starts_with("apps/") || self.dir.starts_with("services/");
        // The scripts of a repository's root often only start the packages below it.
        let has_start = self.scripts().iter().any(|(name, command)| {
            *name == "start" && !(self.dir.is_empty() && loads::starts_packages(command))
        });
        in_apps || (!is_library && (has_start || self.has_framework_config(files)))
    }

    /// Whether a framework's config file says that this is an app. Vite also builds libraries
    /// and runs tests, and needs no config, so there the page counts.
    fn has_framework_config(&self, files: &Files) -> bool {
        frameworks()
            .iter()
            .any(|framework| match framework.id.as_str() {
                "docker-compose" => false,
                "vite" => {
                    let is_there = self.has_config_of(framework, files)
                        || self.dependencies().any(|name| name == "vite");
                    is_there && self.has(files, "index.html")
                }
                _ => self.has_config_of(framework, files),
            })
    }

    fn has_config_of(&self, framework: &Framework, files: &Files) -> bool {
        let mut configs = framework.detect.files.iter();
        configs.any(|file| self.has(files, file))
    }

    fn is_part_of_the_project(&self, env_files: &[EnvFile]) -> bool {
        // Compose files in a `test` folder start what the tests need.
        let own_name = usize::from(!self.has_only_compose());
        let is_sample = self
            .dir
            .rsplit('/')
            .skip(own_name)
            .any(|folder| SAMPLE_FOLDERS.contains(&folder) || folder.starts_with('.'));
        let has_env = env_files.iter().any(|file| file.directory() == self.dir);
        let is_library = LIBRARY_MANIFESTS
            .iter()
            .any(|name| self.manifests.contains(name));
        self.dir.is_empty() || (!is_sample && (self.is_app || has_env || is_library))
    }

    /// The frameworks that load env files here, the one that decides first.
    fn frameworks(&self, root: &Path, files: &Files) -> Vec<&'static Framework> {
        let mut found = if self.is_app {
            frameworks::detect(&root.join(self.dir))
        } else if self.dir.is_empty() {
            Vec::new()
        } else {
            // A library can have a framework as a dependency without being run by it.
            let all = frameworks().iter();
            all.filter(|framework| self.has_config_of(framework, files))
                .collect()
        };
        found.retain(|framework| match framework.id.as_str() {
            "generic" => false,
            // Many projects only have Vite to run tests. An app without a config has a page.
            "vite" => self.has_config_of(framework, files) || self.has(files, "index.html"),
            // A compose file next to an app does not load the app's env files.
            "docker-compose" => self.has_only_compose(),
            _ => true,
        });
        found
    }

    /// Names and commands of the scripts in `package.json`.
    fn scripts(&self) -> Vec<(&str, &str)> {
        let scripts = self.json.as_ref().and_then(|json| json.get("scripts"));
        let scripts = scripts.and_then(Value::as_object);
        scripts
            .into_iter()
            .flatten()
            .filter_map(|(name, command)| Some((name.as_str(), command.as_str()?)))
            .collect()
    }

    /// Names of the npm packages it depends on.
    fn dependencies(&self) -> impl Iterator<Item = &str> {
        let json = self.json.as_ref();
        NPM_SECTIONS
            .iter()
            .filter_map(move |section| json?.get(section)?.as_object())
            .flat_map(|section| section.keys().map(String::as_str))
    }
}

/// Folders of the packages in the repository that `package` depends on, also through others.
fn used_packages(package: &Package<'_>, by_name: &HashMap<&str, &Package<'_>>) -> Vec<String> {
    let mut found: BTreeSet<&str> = BTreeSet::new();
    let mut open = vec![package];
    while let Some(package) = open.pop() {
        for used in package.dependencies().filter_map(|name| by_name.get(name)) {
            if found.insert(used.dir) {
                open.push(used);
            }
        }
    }
    found.remove(package.dir);
    found.into_iter().map(str::to_owned).collect()
}

/// The template in the package's folder, else in the closest folder above it.
fn example_for(dir: &str, env_files: &[EnvFile]) -> Option<String> {
    ancestors(dir).find_map(|folder| {
        let here = env_files.iter().filter(|file| file.directory() == folder);
        main_example(here).map(|file| file.path.clone())
    })
}
