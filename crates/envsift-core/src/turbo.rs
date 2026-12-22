//! The env variables that `turbo.json` lists.
//!
//! Turborepo gives a task only the variables that a `turbo.json` lists, and takes only those in
//! `env` into account for its cache. [`Turbo::lists`] tells where a name is listed for a package.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::comments::{Syntax, blank_comments, blank_literals};
use crate::frameworks::Framework;
use crate::workspace::{App, Workspace, contains, join, read_small};

/// Names of the config file, in the root and in packages.
const FILES: &[&str] = &["turbo.json", "turbo.jsonc"];

/// In a list of a package's config: keep what the root lists.
const KEEP: &str = "$TURBO_EXTENDS$";

/// Variables turbo adds to `env` for a framework, by id, besides the ones with its public prefix.
const INFERRED: &[(&str, &str)] = &[
    ("nuxt", "NUXT_*"),
    ("nuxt", "NITRO_*"),
    ("nuxt", "SERVER_*"),
    ("sveltekit", "VITE_*"),
];

/// Packages of Remix 2, for which turbo adds only `REMIX_*`. React Router comes with Vite.
const REMIX: &[&str] = &["@remix-run/dev", "@remix-run/react", "@remix-run/serve"];

/// Variables every task gets without being listed. See `BUILTIN_PASS_THROUGH_ENV` and
/// `DEFAULT_ENV_VARS` in turbo's `turborepo-env`.
const BUILT_IN: &[&str] = &[
    "APPDATA",
    "AZURE_CLIENT_ID",
    "AZURE_FEDERATED_TOKEN_FILE",
    "AZURE_TENANT_ID",
    "BUILDKIT_*",
    "CI",
    "COLORTERM",
    "COMPOSE_*",
    "COMSPEC",
    "COREPACK_*",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "DOCKER_*",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "ELECTRON_RUN_AS_NODE",
    "FORCE_COLOR",
    "GITHUB_*",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "JB_IDE_*",
    "JB_INTERPRETER",
    "LANG",
    "LD_LIBRARY_PATH",
    "LD_PRELOAD",
    "LIBPATH",
    "LOCALAPPDATA",
    "NEXT_*",
    "NIX_*",
    "NODE_EXTRA_CA_CERTS",
    "NODE_OPTIONS",
    "NODE_USE_SYSTEM_CA",
    "NOW_BUILDER",
    "NO_COLOR",
    "NPM_CONFIG_STORE_DIR",
    "NPM_ID_TOKEN",
    "PATH",
    "PATHEXT",
    "PNPM_HOME",
    "PROGRAMDATA",
    "PWD",
    "RUNNER_*",
    "SHELL",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TERM",
    "TERM_PROGRAM",
    "TMP",
    "TMPDIR",
    "TURBO_*",
    "TZ",
    "USER",
    "USERPROFILE",
    "USE_OUTPUT_FOR_EDGE_FUNCTIONS",
    "VC_MICROFRONTENDS_CONFIG_FILE_NAME",
    "VERCEL",
    "VERCEL_*",
    "VSCODE_*",
    "WINDIR",
    "XAUTHORITY",
    "XDG_DATA_*",
    "XDG_RUNTIME_DIR",
    "__NIXOS_*",
];

/// The packages of a workspace that turbo runs, with the variables their tasks get.
#[derive(Debug, Clone)]
pub struct Turbo {
    packages: Vec<Package>,
}

/// Where a variable is listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Listed {
    /// In `env` or `globalEnv`: tasks get it, and run again when its value changes.
    Env {
        /// The config file, relative to the root.
        file: String,
        /// The first task that lists it, `None` for `globalEnv`.
        task: Option<String>,
    },
    /// In `passThroughEnv` or `globalPassThroughEnv`: tasks get it, but a cached result stays
    /// when its value changes.
    PassThrough {
        /// The config file, relative to the root.
        file: String,
        /// The first task that lists it, `None` for `globalPassThroughEnv`.
        task: Option<String>,
    },
    /// Not listed, but turbo adds it to `env` for the framework of the package.
    Framework,
    /// Not listed, but every task gets it.
    BuiltIn,
}

#[derive(Debug, Clone)]
struct Package {
    dir: String,
    is_loose: bool,
    /// Names turbo adds for the framework.
    inferred: Vec<String>,
    /// The global lists first.
    lists: Vec<List>,
}

/// Config files with the names each one adds to a list.
type Parts = Vec<(String, Vec<String>)>;

/// One list of names, possibly spread over several files.
#[derive(Debug, Clone)]
struct List {
    task: Option<String>,
    /// `env`, not `passThroughEnv`.
    is_env: bool,
    parts: Parts,
}

impl Turbo {
    /// Reads the config files of the workspace. `None` when it does not use turbo.
    pub fn read(workspace: &Workspace) -> Option<Self> {
        let configs = workspace.apps.iter();
        let configs: Vec<Config> = configs
            .filter_map(|app| Config::read(&workspace.root, app))
            .collect();
        let packages: Vec<Package> = workspace
            .apps
            .iter()
            .filter_map(|app| {
                let folder = workspace.root.join(&app.dir);
                let manifest = read_small(&folder.join("package.json"))?;
                Package::new(app, &manifest, &configs)
            })
            .collect();
        (!packages.is_empty()).then_some(Self { packages })
    }

    /// Where `name` is listed for the package in `dir` (as in [`App::dir`]), in any of its tasks.
    /// `None` when turbo does not know it, or does not run this package.
    pub fn lists(&self, dir: &str, name: &str) -> Option<Listed> {
        let package = self.package(dir)?;
        let find = |is_env: bool| {
            let mut lists = package.lists.iter().filter(|list| list.is_env == is_env);
            lists.find_map(|list| Some((list.file_with(name)?.to_owned(), list.task.clone())))
        };
        if let Some((file, task)) = find(true) {
            return Some(Listed::Env { file, task });
        }
        // `"env": ["!NEXT_PUBLIC_X"]`
        let is_excluded = package
            .lists
            .iter()
            .any(|list| list.is_env && list.excludes(name));
        let is_any = |patterns: &[String]| patterns.iter().any(|pattern| matches(pattern, name));
        if !is_excluded && is_any(&package.inferred) {
            return Some(Listed::Framework);
        }
        if let Some((file, task)) = find(false) {
            return Some(Listed::PassThrough { file, task });
        }
        let is_built_in = BUILT_IN.iter().any(|pattern| matches(pattern, name));
        is_built_in.then_some(Listed::BuiltIn)
    }

    /// Whether turbo runs the tasks of the package in `dir`.
    pub fn runs(&self, dir: &str) -> bool {
        self.package(dir).is_some()
    }

    /// Whether any list for the package in `dir` has a name. A project without one does not use
    /// the lists.
    pub fn has_lists(&self, dir: &str) -> bool {
        let lists = self.package(dir).into_iter().flat_map(|it| &it.lists);
        let mut parts = lists.flat_map(|list| &list.parts);
        parts.any(|(_, names)| !names.is_empty())
    }

    /// Whether the package runs in turbo's loose mode, where tasks get every variable and lists
    /// only matter for the cache.
    pub fn is_loose(&self, dir: &str) -> bool {
        self.package(dir).is_some_and(|package| package.is_loose)
    }

    fn package(&self, dir: &str) -> Option<&Package> {
        self.packages.iter().find(|package| package.dir == dir)
    }
}

impl Package {
    fn new(app: &App, manifest: &str, configs: &[Config]) -> Option<Self> {
        let roots = configs.iter().filter(|config| config.extends.is_none());
        let root = roots
            .filter(|config| contains(&config.dir, &app.dir))
            .max_by_key(|config| config.dir.len())?;
        let own = configs.iter().find(|config| config.dir == app.dir);
        let own = own.filter(|config| config.extends.is_some());

        let mut tasks = Tasks::default();
        for (name, task) in root.tasks() {
            if !name.contains('#') {
                tasks.add(root, name, task);
            }
        }
        for (name, task) in root.tasks() {
            // `web#build` takes the place of `build`, `//#lint` is a task of the root.
            let Some((package, name)) = name.split_once('#') else {
                continue;
            };
            if package == app.name || (package == "//" && app.dir == root.dir) {
                tasks.0.retain(|(task, _), _| task != name);
                tasks.add(root, name, task);
            }
        }
        let extended = own.and_then(|config| config.extends.as_ref());
        let extended = extended.into_iter().flatten().filter_map(|name| {
            let mut configs = configs.iter();
            configs.find(|config| config.package == *name && config.extends.is_some())
        });
        for config in extended.chain(own) {
            for (name, task) in config.tasks() {
                tasks.add(config, name, task);
            }
        }

        let global = [
            ("globalEnv", "env", true),
            ("globalPassThroughEnv", "passThroughEnv", false),
        ];
        let settings = root.json.get("global");
        let lists = global.into_iter().filter_map(|(old, new, is_env)| {
            let names = names(&root.json, old).or_else(|| names(settings?, new))?;
            Some(List {
                task: None,
                is_env,
                parts: vec![(root.file.clone(), names)],
            })
        });
        let tasks = tasks.0.into_iter().map(|((task, is_env), parts)| List {
            task: Some(task),
            is_env,
            parts,
        });
        let mode = root.json.get("envMode");
        let mode = mode.or_else(|| settings?.get("envMode"));
        Some(Self {
            dir: app.dir.clone(),
            is_loose: mode.and_then(Value::as_str) == Some("loose"),
            inferred: inferred(app.framework, manifest),
            lists: lists.chain(tasks).collect(),
        })
    }
}

/// Patterns of the names turbo adds for a framework.
fn inferred(framework: Option<&Framework>, manifest: &str) -> Vec<String> {
    let Some(framework) = framework else {
        return Vec::new();
    };
    let has = |package: &&str| manifest.contains(&format!("\"{package}\""));
    if framework.id == "remix" && REMIX.iter().any(has) {
        return vec!["REMIX_*".to_owned()];
    }
    let prefixes = framework.public_prefixes.iter();
    let others = INFERRED.iter().filter(|(id, _)| framework.id == *id);
    prefixes
        .map(|prefix| format!("{prefix}*"))
        .chain(others.map(|(_, pattern)| (*pattern).to_owned()))
        .collect()
}

impl List {
    /// The file that lists `name`.
    fn file_with(&self, name: &str) -> Option<&str> {
        if self.excludes(name) {
            return None;
        }
        let mut parts = self.parts.iter();
        let (file, _) =
            parts.find(|(_, names)| names.iter().any(|pattern| matches(pattern, name)))?;
        Some(file)
    }

    fn excludes(&self, name: &str) -> bool {
        let mut names = self.parts.iter().flat_map(|(_, names)| names);
        names.any(|pattern| {
            let excluded = pattern.strip_prefix('!');
            excluded.is_some_and(|pattern| matches(pattern, name))
        })
    }
}

/// The lists of each task, by its name and whether it is `env`.
#[derive(Debug, Default)]
struct Tasks(BTreeMap<(String, bool), Parts>);

impl Tasks {
    /// Adds a definition, which takes the place of earlier ones unless it says to keep them.
    fn add(&mut self, config: &Config, name: &str, task: &Value) {
        for (key, is_env) in [("env", true), ("passThroughEnv", false)] {
            let Some(names) = names(task, key) else {
                continue;
            };
            let parts = self.0.entry((name.to_owned(), is_env)).or_default();
            if !names.iter().any(|name| name == KEEP) {
                parts.clear();
            }
            parts.push((config.file.clone(), names));
        }
    }
}

/// One `turbo.json`.
#[derive(Debug)]
struct Config {
    /// Name of its package.
    package: String,
    dir: String,
    file: String,
    /// What a package's config builds on. `None` for the config of a root.
    extends: Option<Vec<String>>,
    json: Value,
}

impl Config {
    fn read(root: &Path, app: &App) -> Option<Self> {
        let folder = root.join(&app.dir);
        FILES.iter().find_map(|name| {
            let json = parse(&read_small(&folder.join(name))?)?;
            Some(Self {
                package: app.name.clone(),
                dir: app.dir.clone(),
                file: join(&app.dir, name),
                extends: names(&json, "extends"),
                json,
            })
        })
    }

    /// Names and definitions, also under the `pipeline` of turbo 1.
    fn tasks(&self) -> impl Iterator<Item = (&String, &Value)> {
        let keys = ["pipeline", "tasks"].into_iter();
        keys.filter_map(move |key| self.json.get(key)?.as_object())
            .flatten()
    }
}

/// The strings in the list `key`.
fn names(json: &Value, key: &str) -> Option<Vec<String>> {
    let list = json.get(key)?.as_array()?;
    let names = list.iter().filter_map(Value::as_str);
    Some(names.map(str::to_owned).collect())
}

/// Whether `name` fits a pattern in which `*` stands for any text.
fn matches(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut name) = name.strip_prefix(start) else {
        return false;
    };
    let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
    for part in middle.split('*') {
        let Some(at) = name.find(part) else {
            return false;
        };
        name = &name[at + part.len()..];
    }
    name.ends_with(end)
}

/// Parses JSON with comments and trailing commas.
fn parse(text: &str) -> Option<Value> {
    let text = blank_comments(text, Syntax::Slashes);
    let skeleton = blank_literals(&text, Syntax::Slashes);
    let mut clean = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, _) in skeleton.match_indices(',') {
        if skeleton[at + 1..].trim_start().starts_with(['}', ']']) {
            clean.push_str(&text[copied..at]);
            copied = at + 1;
        }
    }
    clean.push_str(&text[copied..]);
    serde_json::from_str(&clean).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn turbo(files: &[(&str, &str)]) -> Option<Turbo> {
        let dir = tempfile::tempdir().unwrap();
        let mut all = vec![
            (
                "package.json",
                r#"{"name": "root", "workspaces": ["apps/*", "packages/*"]}"#,
            ),
            (
                "apps/web/package.json",
                r#"{"name": "@acme/web", "dependencies": {"next": "16"}}"#,
            ),
            ("packages/db/package.json", r#"{"name": "db"}"#),
        ];
        all.extend(files);
        for (path, text) in all {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Turbo::read(&Workspace::discover(dir.path()).unwrap())
    }

    fn env(file: &str, task: Option<&str>) -> Option<Listed> {
        let task = task.map(str::to_owned);
        let file = file.to_owned();
        Some(Listed::Env { file, task })
    }

    #[test]
    fn reads_the_root_config() {
        let root = r#"{
  // The database, "globalEnv": []
  "globalEnv": ["DATABASE_URL", "AUTH_*", "!AUTH_DEBUG",],
  "globalPassThroughEnv": ["PASS"],
  "tasks": {
    "build": { "env": ["API_KEY", "!NEXT_PUBLIC_HIDDEN"], "passThroughEnv": ["SENTRY_TOKEN"], },
    "@acme/web#build": { "env": ["ONLY_WEB"] },
  },
}"#;
        let turbo = turbo(&[("turbo.json", root)]).unwrap();
        let file = "turbo.json";
        for dir in ["", "apps/web", "packages/db"] {
            assert_eq!(turbo.lists(dir, "DATABASE_URL"), env(file, None));
            assert_eq!(turbo.lists(dir, "AUTH_SECRET"), env(file, None));
            assert_eq!(turbo.lists(dir, "AUTH_DEBUG"), None);
            assert_eq!(turbo.lists(dir, "VERCEL_URL"), Some(Listed::BuiltIn));
        }
        assert_eq!(
            turbo.lists("packages/db", "API_KEY"),
            env(file, Some("build"))
        );
        assert_eq!(turbo.lists("packages/db", "ONLY_WEB"), None);
        assert_eq!(
            turbo.lists("apps/web", "ONLY_WEB"),
            env(file, Some("build"))
        );
        assert_eq!(turbo.lists("apps/web", "API_KEY"), None);
        let pass = |task: Option<&str>| {
            let file = file.to_owned();
            let task = task.map(str::to_owned);
            Some(Listed::PassThrough { file, task })
        };
        assert_eq!(turbo.lists("", "PASS"), pass(None));
        assert_eq!(turbo.lists("", "SENTRY_TOKEN"), pass(Some("build")));
        assert!(turbo.runs("packages/db") && !turbo.runs("elsewhere"));
        assert!(!turbo.is_loose(""));
    }

    #[test]
    fn adds_the_variables_of_the_framework() {
        let config = r#"{"tasks": {"build": {"env": ["!NEXT_PUBLIC_HIDDEN"]}}}"#;
        let turbo = turbo(&[("turbo.json", config)]).unwrap();
        let listed = turbo.lists("apps/web", "NEXT_PUBLIC_URL");
        assert_eq!(listed, Some(Listed::Framework));
        // Tasks still get it, because `NEXT_*` is built in.
        let hidden = turbo.lists("apps/web", "NEXT_PUBLIC_HIDDEN");
        assert_eq!(hidden, Some(Listed::BuiltIn));
        assert_eq!(turbo.lists("packages/db", "VITE_URL"), None);
    }

    #[test]
    fn remix_gets_no_vite_variables() {
        let remix = r#"{"dependencies": {"@remix-run/react": "2"},
            "devDependencies": {"@remix-run/dev": "2", "vite": "6"}}"#;
        let router = r#"{"devDependencies": {"@react-router/dev": "8", "vite": "8"}}"#;
        let turbo = turbo(&[
            ("turbo.json", "{}"),
            ("apps/shop/package.json", remix),
            ("apps/blog/package.json", router),
        ]);
        let turbo = turbo.unwrap();
        assert_eq!(turbo.lists("apps/shop", "VITE_URL"), None);
        let framework = Some(Listed::Framework);
        assert_eq!(turbo.lists("apps/shop", "REMIX_KEY"), framework);
        assert_eq!(turbo.lists("apps/blog", "VITE_URL"), framework);
    }

    #[test]
    fn packages_change_the_lists_of_the_root() {
        let root = r#"{"envMode": "loose", "pipeline": {
            "build": {"env": ["A"]}, "dev": {"env": ["B"]}}}"#;
        let web = r#"{"extends": ["//"], "tasks": {
            "build": {"env": ["$TURBO_EXTENDS$", "C"]}, "dev": {"env": ["D"]}}}"#;
        let files = [("turbo.json", root), ("apps/web/turbo.jsonc", web)];
        let turbo = turbo(&files).unwrap();
        let own = "apps/web/turbo.jsonc";
        assert_eq!(
            turbo.lists("apps/web", "A"),
            env("turbo.json", Some("build"))
        );
        assert_eq!(turbo.lists("apps/web", "C"), env(own, Some("build")));
        assert_eq!(turbo.lists("apps/web", "D"), env(own, Some("dev")));
        assert_eq!(turbo.lists("apps/web", "B"), None);
        assert_eq!(
            turbo.lists("packages/db", "B"),
            env("turbo.json", Some("dev"))
        );
        assert!(turbo.is_loose("apps/web"));
    }

    #[test]
    fn is_nothing_without_turbo() {
        assert!(turbo(&[]).is_none());
    }

    #[test]
    fn matches_wildcards() {
        let fits = [
            ("A", "A"),
            ("A*", "A"),
            ("*_KEY", "API_KEY"),
            ("A*C*E", "A_B_C_D_E"),
            ("*", "X"),
        ];
        for (pattern, name) in fits {
            assert!(matches(pattern, name), "{pattern} {name}");
        }
        let others = [
            ("A", "AB"),
            ("A_*", "A"),
            ("A*C*E", "ACD"),
            ("AB*BA", "ABA"),
            ("\\*", "X"),
        ];
        for (pattern, name) in others {
            assert!(!matches(pattern, name), "{pattern} {name}");
        }
    }
}
