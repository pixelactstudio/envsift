//! Framework detection and env file load order (`packages/rules/frameworks.json`).
//!
//! [`detect`] finds the frameworks of a project from its manifests and config files.
//! [`resolve`] walks the load order of the primary framework and says which file wins for a
//! variable, which files were skipped and why.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::envfiles::{EnvFile, EnvFilesError, discover};
use crate::loader::Loader;
use crate::parser::Entry;
use crate::schema::constant_regex;

/// Raw `packages/rules/frameworks.json`.
pub const FRAMEWORKS_JSON: &str = include_str!("../../../packages/rules/frameworks.json");

/// Placeholder for the mode in load order entries.
const MODE_PLACEHOLDER: &str = "{mode}";

/// Default mode of frameworks that run without one until something sets it.
const NO_MODE: &str = "unset";

/// Dependency sections of `package.json`.
pub(crate) const NPM_SECTIONS: &[&str] = &[
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

/// Files that list Python dependencies.
const PYTHON_MANIFESTS: &[&str] = &[
    "requirements.txt",
    "requirements-dev.txt",
    "requirements/base.txt",
    "pyproject.toml",
    "Pipfile",
    "setup.py",
    "setup.cfg",
];

/// How a framework is recognised. Any match is enough.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detect {
    /// npm packages in `package.json` dependencies.
    #[serde(default)]
    pub npm: Vec<String>,
    /// Composer packages in `composer.json`.
    #[serde(default)]
    pub composer: Vec<String>,
    /// Gems in the `Gemfile`.
    #[serde(default)]
    pub gem: Vec<String>,
    /// Python packages in requirements files or `pyproject.toml`.
    #[serde(default)]
    pub pypi: Vec<String>,
    /// Go modules in `go.mod`.
    #[serde(default)]
    pub go: Vec<String>,
    /// Files whose presence at the root is enough.
    #[serde(default)]
    pub files: Vec<String>,
}

/// One framework and the way it loads env files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Framework {
    /// Stable id, for example `next`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// How to recognise it.
    #[serde(default)]
    pub detect: Detect,
    /// Name prefixes exposed to client code.
    #[serde(default)]
    pub public_prefixes: Vec<String>,
    /// Variable or flag that selects the mode, for example `NODE_ENV`.
    #[serde(default)]
    pub mode_variable: Option<String>,
    /// Mode used when none is given. `unset` when there is none until something sets it; then
    /// the files with `{mode}` in their name do not count.
    pub default_mode: String,
    /// Env files from highest to lowest precedence; `{mode}` is the mode.
    #[serde(default)]
    pub load_order: Vec<String>,
    /// Files skipped in the `test` mode.
    #[serde(default)]
    pub skip_in_test: Vec<String>,
    /// Whether only the first existing file is loaded.
    #[serde(default)]
    pub exclusive: bool,
    /// The library that reads its env files. `None` when an app can choose.
    #[serde(default)]
    pub loader: Option<Loader>,
    /// Whether variables already set in the shell win over env files.
    #[serde(default)]
    pub shell_wins: bool,
    /// What to do after changing an env file.
    pub restart_hint: String,
    /// What to do after changing a value inlined at build time.
    #[serde(default)]
    pub rebuild_hint: Option<String>,
    /// Documentation about env files.
    #[serde(default)]
    pub docs_url: Option<String>,
    /// Extra facts worth knowing.
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Framework {
    /// Load order for a mode, highest precedence first.
    pub fn files_for(&self, mode: &str) -> Vec<String> {
        self.load_order
            .iter()
            .map(|file| file.replace(MODE_PLACEHOLDER, mode))
            .collect()
    }

    /// Whether a file of the load order is loaded alone: once it exists, the files after it do
    /// not count. Wrangler reads no `.env` next to a `.dev.vars`.
    pub fn loads_alone(&self, file: &str) -> bool {
        self.exclusive || file.starts_with(".dev.vars")
    }

    /// The public prefix of `name` in this framework, if any.
    pub fn public_prefix(&self, name: &str) -> Option<&str> {
        self.public_prefixes
            .iter()
            .map(String::as_str)
            .find(|prefix| name.starts_with(prefix))
    }
}

#[derive(Deserialize)]
struct FrameworksFile {
    frameworks: Vec<Framework>,
}

static FRAMEWORKS: LazyLock<Vec<Framework>> = LazyLock::new(|| {
    let file: Result<FrameworksFile, _> = serde_json::from_str(FRAMEWORKS_JSON);
    file.map(|file| file.frameworks).unwrap_or_default()
});

/// Every known framework, in detection order.
pub fn frameworks() -> &'static [Framework] {
    &FRAMEWORKS
}

/// The framework with this id.
pub fn framework(id: &str) -> Option<&'static Framework> {
    frameworks().iter().find(|framework| framework.id == id)
}

/// Frameworks of the project at `root`, in detection order. `generic` when nothing matched.
pub fn detect(root: &Path) -> Vec<&'static Framework> {
    let manifests = Manifests::read(root);
    let mut found: Vec<&'static Framework> = frameworks()
        .iter()
        .filter(|framework| manifests.matches(root, framework))
        .collect();
    if found.is_empty() {
        found.extend(framework("generic"));
    }
    found
}

/// The framework that decides the load order: the first detected one that loads env files.
pub fn primary<'a>(detected: &[&'a Framework]) -> Option<&'a Framework> {
    detected
        .iter()
        .copied()
        .find(|framework| !framework.load_order.is_empty())
        .or_else(|| framework("generic"))
}

/// Dependency names and manifest texts of a project.
#[derive(Debug, Default)]
struct Manifests {
    npm: BTreeSet<String>,
    composer: BTreeSet<String>,
    gemfile: String,
    python: BTreeSet<String>,
    go_mod: BTreeSet<String>,
}

impl Manifests {
    fn read(root: &Path) -> Self {
        let read = |name: &str| fs::read_to_string(root.join(name)).unwrap_or_default();
        let npm = json_keys(&read("package.json"), NPM_SECTIONS);
        let composer = json_keys(&read("composer.json"), &["require", "require-dev"]);
        let mut python = String::new();
        for name in PYTHON_MANIFESTS {
            python.push_str(&read(name));
            python.push('\n');
        }
        let go_mod = read("go.mod");
        Self {
            npm,
            composer,
            gemfile: read("Gemfile"),
            python: python_tokens(&python),
            go_mod: go_mod.split_whitespace().map(str::to_owned).collect(),
        }
    }

    fn matches(&self, root: &Path, framework: &Framework) -> bool {
        let detect = &framework.detect;
        any_in(&detect.npm, &self.npm)
            || any_in(&detect.composer, &self.composer)
            || any_in(&detect.pypi, &self.python)
            || any_in(&detect.go, &self.go_mod)
            || detect.gem.iter().any(|name| has_gem(&self.gemfile, name))
            || detect.files.iter().any(|file| root.join(file).is_file())
    }
}

/// `name==1`, `name[extra]>=1  # why` and `"name",` at the start of a line.
static REQUIREMENT: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(concat!(
        r#"(?m)^\s*["']?([A-Za-z0-9][\w.-]*)(?:\[[^\]\n]*\])?"#,
        r#"\s*(?:[=<>!~]=|[<>;#@]|["']|$)"#,
    ))
});

/// `gem "name"`.
static GEM: LazyLock<Regex> =
    LazyLock::new(|| constant_regex(r#"(?m)^\s*gem\s*\(?\s*["']([^"'\s]+)"#));

/// The packages that the manifests in `folder` ask for, with the version when it is an npm one.
pub(crate) fn dependencies(folder: &Path) -> Vec<(String, String)> {
    let read = |name: &str| fs::read_to_string(folder.join(name)).unwrap_or_default();
    let json: Value = serde_json::from_str(&read("package.json")).unwrap_or_default();
    let sections = NPM_SECTIONS
        .iter()
        .filter_map(|section| json.get(section)?.as_object());
    let npm = sections.flatten().map(|(name, version)| {
        let version = version.as_str().unwrap_or_default();
        (name.clone(), version.to_owned())
    });
    let mut found: Vec<(String, String)> = npm.collect();
    let mut others = json_keys(&read("composer.json"), &["require", "require-dev"]);
    let names_in = |regex: &Regex, text: &str| -> Vec<String> {
        let names = regex.captures_iter(text).filter_map(|it| it.get(1));
        names.map(|name| name.as_str().to_owned()).collect()
    };
    for file in PYTHON_MANIFESTS {
        let text = read(file);
        others.extend(match *file {
            "pyproject.toml" | "Pipfile" => toml_packages(&text),
            _ => names_in(&REQUIREMENT, &text),
        });
    }
    others.extend(names_in(&GEM, &read("Gemfile")));
    others.extend(go_modules(&read("go.mod")));
    found.extend(others.into_iter().map(|name| (name, String::new())));
    found
}

/// The packages in those parts of a `pyproject.toml` or `Pipfile` that list them.
fn toml_packages(text: &str) -> Vec<String> {
    let file: Value = toml::from_str(text).unwrap_or_default();
    let tables = |paths: &[&str]| -> Vec<&Value> {
        let tables = paths.iter().filter_map(|path| file.pointer(path));
        let tables = tables.filter_map(Value::as_object);
        tables.flat_map(serde_json::Map::values).collect()
    };
    // `["name>=1"]`, by itself or in named groups.
    let lists = ["/project/dependencies", "/tool/uv/dev-dependencies"];
    let lists = lists.iter().filter_map(|path| file.pointer(path));
    let groups = tables(&["/project/optional-dependencies", "/dependency-groups"]);
    let lines = lists.chain(groups).filter_map(Value::as_array);
    let lines = lines.flatten().filter_map(Value::as_str);
    let is_end = |c: char| !is_in_package_name(c);
    let listed = lines.filter_map(|line| line.trim().split(is_end).next());
    // `name = "^1"`.
    let keyed = [
        "/tool/poetry/dependencies",
        "/tool/poetry/dev-dependencies",
        "/packages",
        "/dev-packages",
    ];
    let keyed = keyed.iter().filter_map(|path| file.pointer(path));
    let groups = tables(&["/tool/poetry/group"]).into_iter();
    let keyed = keyed.chain(groups.filter_map(|group| group.get("dependencies")));
    let keyed = keyed.filter_map(Value::as_object);
    let names = keyed.flat_map(serde_json::Map::keys).map(String::as_str);
    let names = names.filter(|name| *name != "python").chain(listed);
    names.map(str::to_owned).collect()
}

/// The modules that a `go.mod` asks for: `acme/tool` for `github.com/acme/tool`.
fn go_modules(text: &str) -> Vec<String> {
    let lines = text.lines().map(str::trim_start);
    let lines = lines.filter(|line| !line.starts_with("module "));
    let words = lines.filter_map(|line| line.split("//").next());
    let words = words.flat_map(str::split_whitespace);
    let paths = words.filter_map(|word| word.split_once('/'));
    // `../tool` is a folder.
    let modules = paths.filter(|(host, _)| host.contains('.') && !host.starts_with('.'));
    modules.map(|(_, name)| name.to_owned()).collect()
}

fn any_in(names: &[String], found: &BTreeSet<String>) -> bool {
    names.iter().any(|name| found.contains(name))
}

/// Keys of the given objects in a JSON document.
fn json_keys(text: &str, objects: &[&str]) -> BTreeSet<String> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
        return BTreeSet::new();
    };
    objects
        .iter()
        .filter_map(|object| json.get(object)?.as_object())
        .flat_map(|object| object.keys().cloned())
        .collect()
}

/// Lower-case package-like words of Python manifests.
fn python_tokens(text: &str) -> BTreeSet<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !is_in_package_name(c))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_in_package_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn has_gem(gemfile: &str, name: &str) -> bool {
    gemfile.lines().any(|line| {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix("gem ") else {
            return false;
        };
        let rest = rest.trim_start().trim_start_matches(['"', '\'']);
        rest.strip_prefix(name)
            .is_some_and(|after| after.starts_with(['"', '\'']))
    })
}

/// What happened to one file of the load order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "status", content = "reason")]
pub enum CandidateStatus {
    /// The file is loaded.
    Loaded,
    /// The file does not exist.
    Missing,
    /// The framework skips the file in this mode.
    Skipped(String),
    /// The file exists but is not loaded, because an earlier file already was (exclusive
    /// loaders such as Laravel) or because it is not in the load order at all.
    NotLoaded(String),
}

/// One env file considered for a variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Path relative to the root.
    pub file: String,
    /// Whether and why the file is loaded.
    pub status: CandidateStatus,
    /// The assignment of the variable in this file, if any. Holds the value: never put it
    /// into a report.
    pub entry: Option<Entry>,
}

impl Candidate {
    /// Whether this file is loaded and defines the variable.
    pub fn defines(&self) -> bool {
        self.status == CandidateStatus::Loaded && self.entry.is_some()
    }
}

/// How a variable is resolved by the primary framework.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// The variable.
    pub variable: String,
    /// Framework whose load order was used.
    pub framework: &'static Framework,
    /// Mode used for `{mode}`.
    pub mode: String,
    /// Load order files, highest precedence first.
    pub candidates: Vec<Candidate>,
    /// Other env files at the root that define the variable but are not loaded in this mode.
    pub others: Vec<Candidate>,
}

impl Resolution {
    /// The file whose value is used, unless the shell sets the variable.
    pub fn winner(&self) -> Option<&Candidate> {
        self.candidates.iter().find(|candidate| candidate.defines())
    }

    /// Loaded files that define the variable but lose to the winner.
    pub fn overridden(&self) -> Vec<&Candidate> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.defines())
            .skip(1)
            .collect()
    }
}

/// Errors from [`resolve`].
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// Env files could not be read.
    #[error(transparent)]
    EnvFiles(#[from] EnvFilesError),
    /// The embedded framework rules are empty.
    #[error("the framework rules are missing")]
    NoFrameworks,
}

/// Resolves `variable` for the project at `root` with its primary framework. `mode` defaults to
/// the framework's default mode.
pub fn resolve(
    root: &Path,
    variable: &str,
    mode: Option<&str>,
) -> Result<Resolution, ResolveError> {
    let files = discover(root)?;
    let detected = detect(root);
    let framework = primary(&detected).ok_or(ResolveError::NoFrameworks)?;
    Ok(resolve_with(framework, &files, variable, mode))
}

/// Resolves `variable` against already discovered env files. Only files at the root take part.
pub fn resolve_with(
    framework: &'static Framework,
    files: &[EnvFile],
    variable: &str,
    mode: Option<&str>,
) -> Resolution {
    let mode = mode.unwrap_or(&framework.default_mode).to_owned();
    let at_root = |path: &str| files.iter().find(|file| file.path == path);
    let mut candidates = Vec::new();
    let mut alone: Option<String> = None;
    let paths = framework.files_for(&mode);
    for (template, path) in framework.load_order.iter().zip(paths) {
        if mode == NO_MODE && template.contains(MODE_PLACEHOLDER) {
            continue;
        }
        let file = at_root(&path);
        let status = if mode == "test" && framework.skip_in_test.contains(template) {
            CandidateStatus::Skipped(format!("{path} is not loaded in the test mode"))
        } else if file.is_none() {
            CandidateStatus::Missing
        } else if let Some(only) = &alone {
            CandidateStatus::NotLoaded(format!("{} loads only {only}", framework.name))
        } else {
            alone = framework.loads_alone(&path).then(|| path.clone());
            CandidateStatus::Loaded
        };
        let entry = file.and_then(|file| file.document.get(variable)).cloned();
        candidates.push(Candidate {
            file: path,
            status,
            entry,
        });
    }

    let in_order = |path: &str| candidates.iter().any(|candidate| candidate.file == path);
    let others = files
        .iter()
        .filter(|file| file.directory().is_empty() && !file.is_example())
        .filter(|file| !in_order(&file.path))
        .filter_map(|file| {
            let entry = file.document.get(variable)?.clone();
            let reason = format!("not in the {} load order for mode {mode}", framework.name);
            Some(Candidate {
                file: file.path.clone(),
                status: CandidateStatus::NotLoaded(reason),
                entry: Some(entry),
            })
        })
        .collect();

    Resolution {
        variable: variable.to_owned(),
        framework,
        mode,
        candidates,
        others,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn ids(root: &Path) -> Vec<&'static str> {
        detect(root)
            .into_iter()
            .map(|framework| framework.id.as_str())
            .collect()
    }

    fn winner(resolution: &Resolution) -> Option<&str> {
        resolution.winner().map(|candidate| candidate.file.as_str())
    }

    #[test]
    fn embedded_frameworks_are_valid() {
        let raw: serde_json::Value = serde_json::from_str(FRAMEWORKS_JSON).unwrap();
        let count = raw["frameworks"].as_array().unwrap().len();
        assert_eq!(frameworks().len(), count);
        for framework in frameworks() {
            for file in &framework.skip_in_test {
                assert!(framework.load_order.contains(file), "{}", framework.id);
            }
        }
        assert_eq!(frameworks().last().unwrap().id, "generic");
    }

    #[test]
    fn detects_frameworks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(ids(root), ["generic"]);

        let package = r#"{"dependencies":{"next":"15.0.0","@t3-oss/env-nextjs":"0.11"}}"#;
        write(root, "package.json", package);
        assert_eq!(ids(root), ["next", "t3-env"]);
    }

    #[test]
    fn lists_what_a_project_depends_on() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let package = r#"{"devDependencies":{"ai":"^7.0.1"}}"#;
        write(root, "package.json", package);
        let python = r#"
[project]
name = "shop"
license = "MIT"
readme = "README.md"
requires-python = ">=3.12"
dependencies = ["logfire[fastapi]>=4", "oci"]
[project.urls]
url = "https://acme.dev"
[project.optional-dependencies]
pay = ["stripe ; python_version > '3'"]
[dependency-groups]
dev = ["pytest", { include-group = "lint" }]
[tool.poetry]
version = "1.0.0"
[tool.poetry.dependencies]
python = "^3.12"
httpx = { version = "^1" }
[tool.poetry.group.docs.dependencies]
mkdocs = "^1"
"#;
        write(root, "pyproject.toml", python);
        let requirements = "# not this\nboto3==1.0\nredis\ncelery  # queue\n";
        write(root, "requirements.txt", requirements);
        let setup = "setup(\n    name=\"shop\",\n    version=\"1\",\n)\n";
        write(root, "setup.py", setup);
        let gems = "source \"https://rubygems.org\"\nruby \"3.4\"\ngem \"rails\", \"~> 8\"\n";
        write(root, "Gemfile", gems);
        let modules = "module github.com/acme/shop // here\n\ngo 1.25\n\nrequire (\n\t\
                       github.com/resend/resend-go v2.1.0\n\tgithub.com/aws/smithy-go v1.2.0 \
                       // indirect\n)\nreplace github.com/x/y => ../local/y\n";
        write(root, "go.mod", modules);
        let mut found = dependencies(root);
        assert_eq!(found.remove(0), ("ai".to_owned(), "^7.0.1".to_owned()));
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        let expected = [
            "aws/smithy-go",
            "boto3",
            "celery",
            "httpx",
            "logfire",
            "mkdocs",
            "oci",
            "pytest",
            "rails",
            "redis",
            "resend/resend-go",
            "stripe",
            "x/y",
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn detects_other_ecosystems() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let composer = r#"{"require":{"laravel/framework":"^11"}}"#;
        let gemfile = "source 'https://rubygems.org'\ngem \"rails\", \"~> 8.0\"\n";
        let requirements = "Django>=5.0\ndjango-environ==0.11\n";
        let go_mod = "module x\n\nrequire github.com/joho/godotenv v1.5.1\n";
        write(root, "composer.json", composer);
        write(root, "package.json", r#"{"devDependencies":{"vite":"6"}}"#);
        write(root, "Gemfile", gemfile);
        write(root, "requirements.txt", requirements);
        write(root, "go.mod", go_mod);
        write(root, "compose.yaml", "services: {}\n");
        let found = ids(root);
        let expected = [
            "laravel",
            "rails",
            "django",
            "vite",
            "go-godotenv",
            "docker-compose",
        ];
        assert_eq!(found, expected);
        assert_eq!(primary(&detect(root)).unwrap().id, "laravel");
    }

    #[test]
    fn gem_detection_needs_the_exact_name() {
        assert!(has_gem("gem 'rails'", "rails"));
        assert!(!has_gem("gem 'rails-html-sanitizer'", "rails"));
        assert!(!has_gem("# gem 'rails'", "rails"));
    }

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            write(dir.path(), path, text);
        }
        dir
    }

    const SAMPLE: &[(&str, &str)] = &[
        (".env", "API=from-env\nONLY_BASE=1\n"),
        (".env.local", "API=from-local\n"),
        (".env.development", "API=from-development\n"),
        (".env.staging", "API=from-staging\n"),
    ];

    #[test]
    fn resolves_next_load_order() {
        let dir = project(SAMPLE);
        let files = discover(dir.path()).unwrap();
        let next = framework("next").unwrap();

        let development = resolve_with(next, &files, "API", None);
        assert_eq!(development.mode, "development");
        assert_eq!(winner(&development), Some(".env.local"));
        assert_eq!(development.candidates[0].status, CandidateStatus::Missing);
        assert_eq!(development.overridden().len(), 2);
        assert_eq!(development.others[0].file, ".env.staging");

        let test = resolve_with(next, &files, "API", Some("test"));
        assert!(matches!(
            test.candidates[1].status,
            CandidateStatus::Skipped(_)
        ));
        assert_eq!(winner(&test), Some(".env"));

        let base = resolve_with(next, &files, "ONLY_BASE", None);
        assert_eq!(winner(&base), Some(".env"));
        let missing = resolve_with(next, &files, "NOPE", None);
        assert_eq!(winner(&missing), None);
    }

    #[test]
    fn resolves_vite_load_order() {
        let dir = project(SAMPLE);
        let files = discover(dir.path()).unwrap();
        let vite = framework("vite").unwrap();
        let resolution = resolve_with(vite, &files, "API", None);
        assert_eq!(winner(&resolution), Some(".env.development"));
        let staging = resolve_with(vite, &files, "API", Some("staging"));
        assert_eq!(winner(&staging), Some(".env.staging"));
    }

    #[test]
    fn exclusive_loaders_stop_at_the_first_file() {
        let dir = project(&[(".env", "A=base\n"), (".env.local", "B=local\n")]);
        let files = discover(dir.path()).unwrap();
        let laravel = framework("laravel").unwrap();
        let resolution = resolve_with(laravel, &files, "A", Some("local"));
        assert_eq!(winner(&resolution), None);
        assert!(matches!(
            resolution.candidates[1].status,
            CandidateStatus::NotLoaded(_)
        ));
    }

    #[test]
    fn files_with_a_mode_need_one() {
        let dir = project(&[
            (".env", "A=base\n"),
            (".env.local", "A=local\n"),
            (".dev.vars", "A=base\n"),
            (".dev.vars.development", "A=development\n"),
        ]);
        let files = discover(dir.path()).unwrap();
        for (id, file) in [("laravel", ".env"), ("cloudflare-workers", ".dev.vars")] {
            let resolution = resolve_with(framework(id).unwrap(), &files, "A", None);
            assert_eq!(winner(&resolution), Some(file), "{id}");
            assert_eq!(resolution.candidates[0].file, file, "{id}");
        }
    }

    #[test]
    fn wrangler_merges_env_files_without_dev_vars() {
        let wrangler = framework("cloudflare-workers").unwrap();
        let dir = project(&[
            (".env", "A=base\nB=base\n"),
            (".env.local", "A=local\n"),
            (".env.staging", "A=staging\n"),
        ]);
        let files = discover(dir.path()).unwrap();
        let find = |name: &str, mode: Option<&str>| resolve_with(wrangler, &files, name, mode);
        assert_eq!(winner(&find("A", None)), Some(".env.local"));
        assert_eq!(winner(&find("B", None)), Some(".env"));
        assert_eq!(winner(&find("A", Some("staging"))), Some(".env.staging"));

        write(dir.path(), ".dev.vars", "A=vars\n");
        let files = discover(dir.path()).unwrap();
        assert_eq!(
            winner(&resolve_with(wrangler, &files, "A", None)),
            Some(".dev.vars")
        );
        assert_eq!(winner(&resolve_with(wrangler, &files, "B", None)), None);
    }

    #[test]
    fn picks_the_framework_that_loads_env_files() {
        let cases: &[(&[(&str, &str)], &str)] = &[
            // Plain Vite apps with Svelte have this file too.
            (
                &[
                    ("package.json", r#"{"devDependencies":{"vite":"8"}}"#),
                    ("svelte.config.js", ""),
                ],
                "vite",
            ),
            (&[("src/app.html", "")], "sveltekit"),
            (
                &[(
                    "package.json",
                    r#"{"dependencies":{"expo":"58","vite":"8"}}"#,
                )],
                "expo",
            ),
            (
                &[(
                    "package.json",
                    r#"{"dependencies":{"@tanstack/react-start":"1","vite":"8"}}"#,
                )],
                "tanstack-start",
            ),
            (
                &[(
                    "composer.json",
                    r#"{"require":{"symfony/framework-bundle":"8"}}"#,
                )],
                "symfony",
            ),
            (
                &[("requirements.txt", "flask==3\npython-dotenv\n")],
                "flask",
            ),
            (
                &[(
                    "package.json",
                    r#"{"dependencies":{"hono":"4"},"devDependencies":{"@types/bun":"1"}}"#,
                )],
                "bun",
            ),
            (&[("angular.json", "{}")], "generic"),
        ];
        for (files, expected) in cases {
            let dir = project(files);
            assert_eq!(primary(&detect(dir.path())).unwrap().id, *expected);
        }
    }

    #[test]
    fn resolves_from_disk() {
        let dir = project(&[
            (".env", "A=1\n"),
            ("package.json", r#"{"dependencies":{"vite":"6"}}"#),
        ]);
        let resolution = resolve(dir.path(), "A", Some("production")).unwrap();
        assert_eq!(resolution.framework.id, "vite");
        assert_eq!(resolution.candidates[0].file, ".env.production.local");
        assert_eq!(winner(&resolution), Some(".env"));
    }
}
