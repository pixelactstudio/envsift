//! What the repository says about the variables that a platform should have.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use envsift_core::automatic;
use envsift_core::envfiles::main_example;
use envsift_core::inventory::Inventory;
use envsift_core::schema::Certainty;
use envsift_core::workspace::App;

use crate::commands::setup;
use crate::error::CliError;

/// The names an app needs where it is deployed, or all apps together for `None`: what its example
/// file lists for its code, and what its code does not start without. Without an example file that
/// is everything the code reads. A name that is optional is never among them.
pub fn required(inventory: &Inventory, app: Option<&App>) -> Result<BTreeSet<String>, CliError> {
    let workspace = &inventory.workspace;
    let is_read = |name: &str| {
        let mut readers = inventory.readers(name);
        readers.retain(|reader| app.is_none_or(|app| reader.app.dir == app.dir));
        inventory.is_read(name, &readers)
    };
    let is_open = |name: &str| automatic::set_by(name).is_none() && !inventory.is_optional(name);
    let names = inventory.names();
    let read = names.filter(|name| is_open(name) && is_read(name));
    let read: BTreeSet<String> = read.map(str::to_owned).collect();
    let example = match app {
        Some(app) => app.example.clone(),
        None => main_example(&workspace.env_files).map(|file| file.path.clone()),
    };
    let Some(example) = example else {
        return Ok(read);
    };
    let folder = example.rsplit_once('/').map_or("", |(folder, _)| folder);
    let Some(schema) = setup::read_schema(&workspace.root.join(folder))? else {
        return Ok(read);
    };
    let needs = inventory.needs(&read).into_values();
    let needs = needs.filter(|need| need.required);
    let mut required: BTreeSet<String> = needs.map(|need| need.variable).collect();
    // An example file for several apps does not say which of them reads what.
    let is_own = app.is_none_or(|app| app.dir == folder);
    for item in schema.items {
        let is_used = if inventory.mentions_name(&item.name) {
            is_read(&item.name)
        } else {
            is_own
        };
        if item.certainty == Certainty::Decorator && !item.required {
            required.remove(&item.name);
        } else if item.required && is_used && is_open(&item.name) {
            required.insert(item.name);
        }
    }
    Ok(required)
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

    #[test]
    fn an_app_needs_what_its_code_reads() {
        let (_dir, inventory) = repository(&[
            (
                "package.json",
                r#"{ "private": true, "workspaces": ["apps/*"] }"#,
            ),
            (
                "apps/web/package.json",
                r#"{ "name": "web", "scripts": { "start": "node ." } }"#,
            ),
            (
                "apps/api/package.json",
                r#"{ "name": "api", "scripts": { "start": "node ." } }"#,
            ),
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
        let of = |dir: &str| required(&inventory, inventory.workspace.app(dir)).unwrap();
        assert_eq!(of("apps/web"), set(&["BOTH", "WEB_URL"]));
        // The code of the API does not start without `STOPS`, which nobody wrote down.
        assert_eq!(of("apps/api"), set(&["API_KEY", "BOTH", "STOPS"]));
        let all = required(&inventory, None).unwrap();
        assert_eq!(all, set(&["API_KEY", "BOTH", "STOPS", "WEB_URL"]));

        let names = set(&["AWS_REGION", "DB_PASSWORD", "NOT_LISTED", "OLD"]);
        assert_eq!(unknown(&inventory, &names), set(&["OLD"]));
    }

    #[test]
    fn without_an_example_the_code_decides() {
        let code = "use(process.env.A, process.env.NODE_ENV);\n";
        let (_dir, inventory) = repository(&[("index.js", code)]);
        assert_eq!(required(&inventory, None).unwrap(), set(&["A"]));
    }

    #[test]
    fn decorators_decide() {
        let example = "# @optional\nA=\n# @required\nB=\nC=\n";
        let code = "if (!process.env.A) throw new Error('A');\n";
        let files = [("index.js", code), (".env.example", example)];
        let (_dir, inventory) = repository(&files);
        // Nothing reads `C`, but the file of the app lists it.
        assert_eq!(required(&inventory, None).unwrap(), set(&["B", "C"]));
    }
}
