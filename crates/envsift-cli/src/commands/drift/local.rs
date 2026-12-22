//! What the repository says about the variables that a platform should have.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::automatic;
use envsift_core::envfiles::{EnvFile, main_example};
use envsift_core::inventory::{CONFIG_LANGUAGES, Inventory};
use envsift_core::needs::{self, runs_at_start};
use envsift_core::scanner::{Scope, Usage};
use envsift_core::schema::{self, Certainty, SchemaItem};
use envsift_core::workspace::App;

use crate::commands::setup;
use crate::error::CliError;

/// The names an app uses where it is deployed. Names that a system or a platform sets by itself are
/// not among them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Needed {
    /// Names that the platform should have.
    pub required: BTreeSet<String>,
    /// Those of them that the app does not start without.
    pub to_start: BTreeSet<String>,
    /// Those of them that the code only names, in a way that the scanner does not know.
    pub named: BTreeSet<String>,
    /// Names that a template lists and that the code can do without.
    pub optional: BTreeSet<String>,
    /// Whether no code was found that reads a variable. The names are those of the example file
    /// then, when the app has one of its own.
    pub is_unread: bool,
}

impl Needed {
    /// Reads what one app needs, or all apps together for `None`: what a template lists for its
    /// code, and what its code does not start without. Without a template that is everything the
    /// code reads.
    pub fn read(inventory: &Inventory, app: Option<&App>) -> Result<Self, CliError> {
        let root = &inventory.workspace.root;
        let runs = |package: &App| app.is_none_or(|app| inventory.runs(app, package));
        let packages = inventory.workspace.apps.iter();
        let (own, others): (Vec<&App>, Vec<&App>) = packages.partition(|&package| runs(package));
        // A folder with other code can hold a package that the app uses.
        let is_above = |other: &App| {
            let mut own = own.iter();
            own.any(|package| Path::new(&package.dir).starts_with(&other.dir))
        };
        let others = others.into_iter().filter(|&other| !is_above(other));
        let others: Vec<PathBuf> = others.map(|other| root.join(&other.dir)).collect();

        let reads = reads(inventory, app);
        let listed = listed(inventory, app, &own);
        let items = items(inventory, app)?;
        let read: BTreeSet<&str> = reads.iter().map(|it| it.variable.as_str()).collect();
        let is_unread = read.is_empty();
        // An example file for several apps does not say which of them needs a name.
        let folder = example(inventory, app).map(|(folder, _)| folder);
        let is_own = app.is_none_or(|app| folder == Some(app.dir.as_str()));
        let is_open = |item: &&SchemaItem| is_own && !read.contains(item.name.as_str());
        let open: Vec<&SchemaItem> = items.iter().filter(is_open).collect();
        let by_word = if is_unread {
            Vec::new()
        } else {
            let open: Vec<&str> = open.iter().map(|item| item.name.as_str()).collect();
            inventory.named_in_app(app, &open)
        };
        // Without any read the code can be in a language that the scanner does not know, so every
        // name of the example counts. One that it calls required counts when nothing mentions it.
        let is_said = |item: &SchemaItem| {
            is_unread || (said(item) == Some(true) && !inventory.mentions_name(&item.name))
        };
        let mut names = read;
        let from_example = open.iter().filter(|item| is_said(item));
        names.extend(from_example.map(|item| item.name.as_str()));
        names.extend(by_word.iter().map(|it| it.variable.as_str()));
        let wanted = names.iter().chain(&listed).map(|name| (*name).to_owned());
        let wanted: BTreeSet<String> = wanted.collect();
        let needs = needs::find(root, &reads, &inventory.files, &wanted, &others);
        names.extend(needs.keys().map(String::as_str));
        let mut answered = needs::answered(root, &reads);
        answered.extend(needs::answered(root, &by_word));

        names.retain(|name| automatic::set_by(name).is_none());
        let mut needed = Self {
            is_unread,
            ..Self::default()
        };
        for name in names {
            let item = items.iter().find(|item| item.name == name);
            let decorated = item.filter(|item| item.certainty == Certainty::Decorator);
            let is_off = decorated.is_some_and(|item| !item.required);
            let need = needs.get(name);
            let stops = !is_off && need.is_some_and(|need| need.required_in_production);
            // The word of the template counts more than an `if` in the code, but not more than a
            // default there.
            let is_wanted = item.and_then(said).unwrap_or(!answered.contains(name));
            let is_wanted = is_wanted && need.is_none();
            if stops {
                needed.to_start.insert(name.to_owned());
            } else if is_wanted && by_word.iter().any(|it| it.variable == name) {
                needed.named.insert(name.to_owned());
            }
            if stops || (is_wanted && listed.contains(name)) {
                needed.required.insert(name.to_owned());
            } else if listed.contains(name) {
                needed.optional.insert(name.to_owned());
            }
        }
        Ok(needed)
    }
}

/// Whether the template says that a name is required. `None` when it does not say.
fn said(item: &SchemaItem) -> Option<bool> {
    (item.certainty != Certainty::Unknown).then_some(item.required)
}

/// Every read in the code that runs where the app is deployed.
fn reads(inventory: &Inventory, app: Option<&App>) -> Vec<Usage> {
    let mentions = inventory.names().flat_map(|name| inventory.mentions(name));
    let reads = mentions.filter(|it| {
        it.scope == Scope::App
            && app.is_none_or(|app| inventory.runs(app, it.package))
            && !CONFIG_LANGUAGES.contains(&it.usage.language.as_str())
            && runs_at_start(&it.usage.file)
    });
    reads.map(|it| it.usage.clone()).collect()
}

/// The names in the templates of an app and of the packages it uses. A template further up, such as
/// the one at the root, is about other apps too, so there only names count that the own code of the
/// app reads. An app without a template gets the names in every template, and without any template
/// every name that the code mentions counts.
fn listed<'a>(inventory: &'a Inventory, app: Option<&App>, own: &[&App]) -> BTreeSet<&'a str> {
    let files = inventory.workspace.env_files.iter();
    let files: Vec<&EnvFile> = files.filter(|file| file.is_example()).collect();
    if files.is_empty() {
        return inventory.names().collect();
    }
    let folder = example(inventory, app).map(|(folder, _)| folder);
    let app = app.filter(|app| app.example.is_some());
    let is_read_by_app = |name: &str| {
        let readers = inventory.readers(name).into_iter();
        let mut direct = readers.filter(|reader| reader.direct);
        direct.any(|reader| app.is_some_and(|app| reader.app.dir == app.dir))
    };
    let mut names = BTreeSet::new();
    for file in files {
        let found = file.document.entries.iter().map(|entry| entry.key.as_str());
        let above = file.directory();
        if app.is_none() || folder == Some(above) || own.iter().any(|it| it.dir == above) {
            names.extend(found);
        } else if app.is_some_and(|app| Path::new(&app.dir).starts_with(above)) {
            names.extend(found.filter(|name| is_read_by_app(name)));
        }
    }
    names
}

/// The example file of an app, or the main one of the repository, with the folder it is in.
fn example<'a>(inventory: &'a Inventory, app: Option<&'a App>) -> Option<(&'a str, &'a str)> {
    let path = match app {
        Some(app) => app.example.as_deref()?,
        None => main_example(&inventory.workspace.env_files)?.path.as_str(),
    };
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    Some((folder, path))
}

/// What the example file says about its names, together with an `.env.schema` next to it.
fn items(inventory: &Inventory, app: Option<&App>) -> Result<Vec<SchemaItem>, CliError> {
    let Some((folder, path)) = example(inventory, app) else {
        return Ok(Vec::new());
    };
    let root = &inventory.workspace.root;
    let found = setup::read_schema(&root.join(folder))?;
    let schema = found.unwrap_or_else(|| {
        // A file with a name of its own, such as `.env.prod.example`.
        schema::parse(&fs::read_to_string(root.join(path)).unwrap_or_default())
    });
    Ok(schema.items)
}

/// The names that nothing in the repository mentions.
pub fn unknown(inventory: &Inventory, names: &BTreeSet<String>) -> BTreeSet<String> {
    let is_known = |name: &str| {
        inventory.mentions_name(name)
            || !inventory.listed_in(name).is_empty()
            || automatic::set_by(name).is_some()
            || automatic::is_read_by_libraries(name)
    };
    let names = names.iter().map(String::as_str);
    let names: Vec<&str> = names.filter(|name| !is_known(name)).collect();
    let found = inventory.all_named_in_code(&names);
    let unknown = names.into_iter().filter(|name| !found.contains_key(*name));
    unknown.map(str::to_owned).collect()
}

/// What the GitHub workflows take from the repository, in upper case as GitHub stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct References {
    /// `secrets.X`
    pub secrets: BTreeSet<String>,
    /// `vars.X`
    pub variables: BTreeSet<String>,
}

impl References {
    /// Whether no workflow needs anything.
    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty() && self.variables.is_empty()
    }

    /// Every name.
    pub fn names(&self) -> BTreeSet<String> {
        self.secrets.union(&self.variables).cloned().collect()
    }
}

/// `secrets.X` and `vars.X` in `.github/workflows/*.yml`.
pub fn workflow_references(root: &Path) -> References {
    let mut references = References::default();
    let folder = root.join(".github").join("workflows");
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    for path in files.map(|entry| entry.path()) {
        let extension = path.extension().and_then(|extension| extension.to_str());
        if matches!(extension, Some("yml" | "yaml")) {
            let text = fs::read_to_string(&path).unwrap_or_default();
            add_references(&text, &mut references);
        }
    }
    references
}

fn add_references(text: &str, references: &mut References) {
    // A workflow that others call gets these from them.
    let head = text.split("\njobs:").next().unwrap_or_default();
    let inputs: BTreeSet<String> = if head.contains("workflow_call") {
        let lines = head.lines().map(str::trim);
        let names = lines.filter_map(|line| line.strip_suffix(':'));
        names.map(str::to_ascii_uppercase).collect()
    } else {
        BTreeSet::new()
    };
    for expression in expressions(text) {
        for name in members(expression, "secrets.") {
            if name != "GITHUB_TOKEN" && !inputs.contains(&name) {
                references.secrets.insert(name);
            }
        }
        references.variables.extend(members(expression, "vars."));
    }
}

/// The parts of a workflow that GitHub evaluates: `${{ ... }}` and the condition after `if:`.
fn expressions(text: &str) -> Vec<&str> {
    let mut found: Vec<&str> = text
        .split("${{")
        .skip(1)
        .filter_map(|rest| Some(rest.split_once("}}")?.0))
        .collect();
    let lines = text.lines().map(|line| line.trim_start_matches([' ', '-']));
    found.extend(lines.filter_map(|line| line.strip_prefix("if:")));
    found
}

/// Names behind `object`, as in `secrets.NPM_TOKEN`.
fn members(expression: &str, object: &str) -> Vec<String> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let found = expression.match_indices(object).filter(|(start, _)| {
        let before = expression[..*start].chars().next_back();
        !before.is_some_and(|c| is_word(c) || c == '.')
    });
    let names = found.map(|(start, _)| {
        let rest = &expression[start + object.len()..];
        let end = rest.find(|c: char| !is_word(c)).unwrap_or(rest.len());
        rest[..end].to_ascii_uppercase()
    });
    names.filter(|name| !name.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn references(text: &str) -> References {
        let mut references = References::default();
        add_references(text, &mut references);
        references
    }

    #[test]
    fn finds_what_workflows_use() {
        let text = "on: push\njobs:\n  deploy:\n    if: vars.IS_LIVE == 'true'\n    env:\n      \
                    TOKEN: ${{ secrets.npm_token || secrets.NODE_AUTH }}\n      \
                    X: ${{ vars.REGION }}\n      Y: ${{ secrets.GITHUB_TOKEN }}\n      \
                    Z: ${{ github.secrets.NOPE }}\n    steps:\n      \
                    - run: cat secrets.json vars.txt\n";
        let found = references(text);
        assert_eq!(found.secrets, set(&["NODE_AUTH", "NPM_TOKEN"]));
        assert_eq!(found.variables, set(&["IS_LIVE", "REGION"]));
        let called = "on:\n  workflow_call:\n    secrets:\n      TOKEN:\n        required: true\n\
                      jobs:\n  a:\n    env:\n      A: ${{ secrets.TOKEN }}\n      \
                      B: ${{ secrets.OTHER }}\n";
        assert_eq!(references(called).names(), set(&["OTHER"]));
    }

    /// A repository with two apps, a shared package and the env files of each.
    fn repository(files: &[(&str, &str)]) -> (tempfile::TempDir, Inventory) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let inventory = Inventory::read(dir.path()).unwrap();
        (dir, inventory)
    }

    /// The names one app needs, or all apps together.
    fn needed(inventory: &Inventory, app: Option<&str>) -> Needed {
        let app = app.map(|dir| inventory.workspace.app(dir).unwrap());
        Needed::read(inventory, app).unwrap()
    }

    const ROOT: (&str, &str) = (
        "package.json",
        r#"{ "private": true, "workspaces": ["apps/*", "packages/*"] }"#,
    );
    const WEB: (&str, &str) = (
        "apps/web/package.json",
        r#"{ "name": "web", "scripts": { "start": "node ." }, "dependencies": { "db": "*" } }"#,
    );
    const API: (&str, &str) = (
        "apps/api/package.json",
        r#"{ "name": "api", "scripts": { "start": "node ." } }"#,
    );
    const DB: (&str, &str) = ("packages/db/package.json", r#"{ "name": "db" }"#);

    #[test]
    fn an_app_needs_what_its_code_reads() {
        let (_dir, inventory) = repository(&[
            ROOT,
            WEB,
            API,
            (
                "compose.yaml",
                "services:\n  db:\n    environment:\n      A: ${DB_PASSWORD}\n",
            ),
            (
                ".env.example",
                "WEB_URL=\nAPI_KEY=\nDB_PASSWORD=\nBOTH=\n# optional\nEXTRA=\n",
            ),
            (
                "apps/web/index.js",
                "use(process.env.WEB_URL, process.env.BOTH, process.env.EXTRA);\n\
                 use(process.env.NODE_ENV, process.env.NOT_LISTED);\n",
            ),
            (
                "apps/api/index.js",
                "use(process.env.API_KEY, process.env.BOTH);\n\
                 if (!process.env.STOPS) throw new Error('STOPS');\n",
            ),
        ]);
        let web = needed(&inventory, Some("apps/web"));
        assert_eq!(web.required, set(&["BOTH", "WEB_URL"]));
        assert_eq!(web.to_start, set(&[]));
        assert_eq!(web.optional, set(&["EXTRA"]));
        // The code of the API does not start without `STOPS`, which nobody wrote down.
        let api = needed(&inventory, Some("apps/api"));
        assert_eq!(api.required, set(&["API_KEY", "BOTH", "STOPS"]));
        assert_eq!(api.to_start, set(&["STOPS"]));
        let all = needed(&inventory, None).required;
        assert_eq!(all, set(&["API_KEY", "BOTH", "STOPS", "WEB_URL"]));

        let names = set(&["AWS_REGION", "DB_PASSWORD", "NOT_LISTED", "OLD"]);
        assert_eq!(unknown(&inventory, &names), set(&["OLD"]));
    }

    #[test]
    fn only_code_that_runs_in_the_app_counts() {
        let stop = "if (!process.env.SHARED) throw new Error('SHARED');\n\
                    use(process.env.LIMIT);\n";
        let (_dir, inventory) = repository(&[
            ROOT,
            WEB,
            API,
            DB,
            (
                "apps/web/index.js",
                "use(process.env.SHARED ?? 'x', process.env.WEB_KEY);\n\
                 use(process.env.LIMIT ?? 3000);\n",
            ),
            ("apps/web/e2e/login.js", "use(process.env.TEST_USER);\n"),
            ("apps/web/a.stories.js", "use(process.env.STORY);\n"),
            // The API does not start without `SHARED`, the web app does.
            ("apps/api/env.config.js", stop),
            ("packages/db/index.js", "use(process.env.DB_POOL);\n"),
            (
                "packages/db/env.ts",
                "z.object({\n  DB_URL: z.string(),\n}).parse(process.env);\n",
            ),
            ("packages/db/.env.example", "DB_POOL=\nDB_URL=\n"),
            (
                "apps/web/.env.example",
                "SHARED=\nWEB_KEY=\nLIMIT=\nTEST_USER=\nSTORY=\n",
            ),
        ]);
        let web = needed(&inventory, Some("apps/web"));
        assert_eq!(web.required, set(&["DB_POOL", "DB_URL", "WEB_KEY"]));
        assert_eq!(web.to_start, set(&["DB_URL"]));
        assert_eq!(web.optional, set(&["LIMIT", "SHARED"]));
        let api = needed(&inventory, Some("apps/api"));
        assert_eq!(api.required, set(&["LIMIT", "SHARED"]));
    }

    #[test]
    fn a_template_above_the_app_is_about_other_apps_too() {
        let (_dir, inventory) = repository(&[
            ROOT,
            WEB,
            DB,
            (
                "apps/web/index.js",
                "use(process.env.DIRECT, process.env.OWN);\n",
            ),
            (
                "packages/db/index.js",
                "use(process.env.SHARED, process.env.OWN_SHARED);\n",
            ),
            (".env.example", "DIRECT=\nSHARED=\n"),
            ("apps/web/.env.example", "OWN=\nOWN_SHARED=\n"),
        ]);
        let web = needed(&inventory, Some("apps/web"));
        assert_eq!(web.required, set(&["DIRECT", "OWN", "OWN_SHARED"]));
    }

    #[test]
    fn names_that_the_code_asks_about_are_optional() {
        let (_dir, inventory) = repository(&[
            (
                "index.js",
                "if (process.env.SENTRY_DSN) init(process.env.SENTRY_DSN);\n\
                 const isLocal = process.env.LOCAL === 'true';\n\
                 use(process.env.KEY, process.env.HIDDEN);\n\
                 if (process.env.SAID) use(process.env.SAID);\nload('WORD');\n",
            ),
            // A template with a name of its own counts too.
            (
                ".env.prod.example",
                "SENTRY_DSN=\nLOCAL=\nKEY=\nWORD=\nGONE=\n\n# Required.\nSAID=\n",
            ),
        ]);
        let all = needed(&inventory, None);
        // Something may read `WORD`, and nothing in the code has `GONE`.
        assert_eq!(all.required, set(&["KEY", "SAID", "WORD"]));
        assert_eq!(all.named, set(&["WORD"]));
        assert_eq!(all.optional, set(&["LOCAL", "SENTRY_DSN"]));
    }

    #[test]
    fn without_an_example_the_code_decides() {
        let code = "use(process.env.A, process.env.NODE_ENV);\nuse(process.env.B ?? 1);\n";
        let (_dir, inventory) = repository(&[("index.js", code)]);
        let all = needed(&inventory, None);
        assert_eq!(all.required, set(&["A"]));
        assert_eq!(all.optional, set(&["B"]));
    }

    #[test]
    fn code_that_the_scanner_does_not_know_leaves_the_example() {
        let api = (
            "apps/api/package.json",
            r#"{ "name": "api", "scripts": { "start": "dart run" } }"#,
        );
        let (_dir, inventory) = repository(&[
            ROOT,
            WEB,
            api,
            ("apps/web/index.js", "use(process.env.WEB_KEY);\n"),
            ("apps/web/.env.example", "WEB_KEY=\nGONE=\n"),
            ("apps/api/main.dart", "Platform.environment['API_KEY'];\n"),
            ("apps/api/.env.example", "API_KEY=\n# optional\nREGION=\n"),
        ]);
        let api = needed(&inventory, Some("apps/api"));
        assert_eq!(api.required, set(&["API_KEY"]));
        assert_eq!(api.optional, set(&["REGION"]));
        assert!(api.is_unread);
        let web = needed(&inventory, Some("apps/web"));
        assert_eq!(web.required, set(&["WEB_KEY"]));
        assert!(!web.is_unread);
    }

    #[test]
    fn names_that_only_the_getter_of_the_app_reads_count() {
        // The scanner knows functions like this one, but not as a method.
        let env = "type Names = {\n  JWT_SECRET: string;\n  API_URL: string;\n};\n\
                   export const Env = {\n read(key: keyof Names, other?: string) {\n  \
                   const value = process.env[key] ?? other;\n  \
                   if (value === undefined) throw new Error(key);\n  return value;\n }\n};\n";
        let config = "export default {\n  port: process.env.API_PORT,\n  \
                      read: Env.read('DATABASE_READ_URL'),\n  \
                      url: Env.read('API_URL', 'http://localhost'),\n  \
                      secret: Env.read('JWT_SECRET'),\n};\n";
        let (_dir, inventory) = repository(&[
            ROOT,
            WEB,
            API,
            ("apps/api/src/env.ts", env),
            ("apps/api/src/config/app.ts", config),
            ("apps/api/src/app.test.ts", "Env.read('TEST_KEY');\n"),
            ("apps/api/README.md", "Set DOCS_KEY first.\n"),
            (
                "apps/api/.env.example",
                "API_PORT=\nAPI_URL=\nJWT_SECRET=\n\
                 DATABASE_READ_URL=\nTEST_KEY=\nDOCS_KEY=\nIMAGE=\nWEB_KEY=\n",
            ),
            // Known to the scanner, but not from code that runs in the API.
            (
                "compose.yaml",
                "services:\n  api:\n    image: ${IMAGE}\n    environment:\n      \
                 JWT_SECRET: ${JWT_SECRET}\n",
            ),
            (
                "apps/web/index.js",
                "use(process.env.JWT_SECRET, Env.read('WEB_KEY'));\n",
            ),
        ]);
        let api = needed(&inventory, Some("apps/api"));
        let required = ["API_PORT", "DATABASE_READ_URL", "JWT_SECRET"];
        assert_eq!(api.required, set(&required));
        assert_eq!(api.named, set(&required[1..]));
        assert_eq!(api.to_start, set(&[]));
        assert_eq!(api.optional, set(&["API_URL"]));
    }

    #[test]
    fn a_deployed_app_needs_what_its_schema_asks_for_in_production() {
        let schema = "createEnv({\n  server: {\n    AUTH_SECRET:\n      \
                      process.env.NODE_ENV === 'production'\n        ? z.string()\n        \
                      : z.string().optional(),\n    REGION: z.string().optional(),\n  },\n});\n";
        let example = "AUTH_SECRET=\nREGION=\n";
        let files = [("env.ts", schema), (".env.example", example)];
        let (_dir, inventory) = repository(&files);
        let all = needed(&inventory, None);
        assert_eq!(all.to_start, set(&["AUTH_SECRET"]));
        assert_eq!(all.required, set(&["AUTH_SECRET"]));
        assert_eq!(all.optional, set(&["REGION"]));
    }

    #[test]
    fn decorators_decide() {
        let example = "# @optional\nA=\n# @required\nB=\nC=\n";
        let code = "if (!process.env.A) throw new Error('A');\n";
        let files = [("index.js", code), (".env.example", example)];
        let (_dir, inventory) = repository(&files);
        // Nothing reads `C`, but in a file with decorators every other name is required.
        let all = needed(&inventory, None);
        assert_eq!(all.required, set(&["B", "C"]));
        assert_eq!(all.optional, set(&["A"]));
        assert_eq!(all.to_start, set(&[]));
    }
}
