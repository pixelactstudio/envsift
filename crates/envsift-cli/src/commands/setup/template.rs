//! Finding the example file that `envsift setup` fills in, and the file to write.

use std::path::{Component, Path, PathBuf};

use envsift_core::envfiles;
use envsift_core::schema::{self, Schema};

use crate::commands::Context;
use crate::error::CliError;
use crate::share::files::read_optional;

/// Example files, in the order they are looked for.
pub const EXAMPLE_FILES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// Schema file read on top of the example file.
pub const SCHEMA_FILE: &str = ".env.schema";

/// Endings of files that are templates and get committed.
const TEMPLATE_ENDINGS: &[&str] = &[
    ".example",
    ".sample",
    ".template",
    ".dist",
    ".defaults",
    ".schema",
];

/// Most commands listed when it is not clear what to set up.
pub const MAX_LISTED: usize = 8;

/// The example file and what to do with it.
pub struct Template {
    /// Name as the user knows it, for example `.env.example`.
    pub name: String,
    /// File to write.
    pub target: PathBuf,
    /// Its variables.
    pub schema: Schema,
    /// Decorators that were ignored, as `file:line: message`.
    pub warnings: Vec<String>,
}

impl Template {
    /// Reads example and schema files, each with the name that people see. The first one names
    /// the template. `root` is the folder that names are relative to.
    pub fn read(
        root: &Path,
        target: PathBuf,
        files: &[(String, PathBuf)],
    ) -> Result<Self, CliError> {
        if without_ending(&target).is_some() {
            return Err(CliError::Usage(format!(
                "{} is an example file that people commit",
                relative(root, &target)
            ))
            .next_step("write the values to another file"));
        }
        let mut warnings = Vec::new();
        let mut schema = Schema::default();
        for (name, path) in files {
            let text = std::fs::read_to_string(path)
                .map_err(|error| CliError::io(format!("reading {name}"), error))?;
            let parsed = parse(name, &text);
            let ignored = parsed.warnings.iter();
            warnings.extend(
                ignored.map(|warning| format!("{name}:{}: {}", warning.line, warning.message)),
            );
            schema.merge(parsed);
        }
        Ok(Self {
            name: files.first().map(|(name, _)| name.clone()).unwrap_or_default(),
            target,
            schema,
            warnings,
        })
    }
}

/// The project's example and schema files merged, or `None` when there are none. Decorator
/// warnings are dropped; `setup` prints them.
pub fn read_schema(root: &Path) -> Result<Option<Schema>, CliError> {
    let files = schema_files(root)?;
    Ok(files
        .into_iter()
        .map(|(_, schema)| schema)
        .reduce(|mut base, next| {
            base.merge(next);
            base
        }))
}

/// The first example file and `.env.schema`, each parsed, in that order.
fn schema_files(root: &Path) -> Result<Vec<(&'static str, Schema)>, CliError> {
    let mut files = Vec::new();
    for name in EXAMPLE_FILES {
        if let Some(text) = read_optional(&root.join(name))? {
            files.push((*name, parse(name, &text)));
            break;
        }
    }
    if let Some(text) = read_optional(&root.join(SCHEMA_FILE))? {
        files.push((SCHEMA_FILE, parse(SCHEMA_FILE, &text)));
    }
    Ok(files)
}

fn parse(name: &str, text: &str) -> Schema {
    if name.ends_with(SCHEMA_FILE) {
        schema::parse_env_schema(text)
    } else {
        schema::parse(text)
    }
}

/// `.env.appStore` for `.env.appStore.example`; `None` for a file that is not a template.
pub fn without_ending(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let base = TEMPLATE_ENDINGS
        .iter()
        .find_map(|ending| name.strip_suffix(ending))
        .filter(|base| !base.is_empty())?;
    Some(path.with_file_name(base))
}

/// `path` as seen from the folder `root`, with `/` separators. A path that has nothing in common
/// with it stays as it is.
pub fn relative(root: &Path, path: &Path) -> String {
    let shared = root
        .ancestors()
        .enumerate()
        // The top of a disk is not worth a row of `../`.
        .filter(|(ups, folder)| *ups == 0 || folder.parent().is_some())
        .find_map(|(ups, folder)| Some((ups, path.strip_prefix(folder).ok()?)));
    let Some((ups, inside)) = shared else {
        return path.display().to_string();
    };
    let parts: Vec<String> = std::iter::repeat_n("..".to_owned(), ups)
        .chain(
            inside
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned()),
        )
        .collect();
    parts.join("/")
}

/// Whether `path` is in the folder `root` or below it.
pub fn is_inside(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|inside| {
        inside
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    })
}

/// Says that there is no example file, with the command for every other one in the project.
pub fn no_example(ctx: &Context) -> CliError {
    let place = if ctx.root == Path::new(".") {
        "this folder".to_owned()
    } else {
        ctx.root.display().to_string()
    };
    let mut files = envfiles::discover(&ctx.root).unwrap_or_default();
    // The nearest folders first, and `.env.dev.example` before `.env.dev-azure.example`.
    files.sort_by_key(|file| {
        let folders = file.path.matches('/').count();
        (folders, file.directory().to_owned(), file.path.len())
    });
    let commands: Vec<String> = files
        .iter()
        .filter(|file| without_ending(Path::new(file.file_name())).is_some())
        .map(|file| match (file.directory(), file.file_name()) {
            ("", name) => format!("`envsift setup {name} --out .env`"),
            (folder, name) if EXAMPLE_FILES.contains(&name) => {
                format!("`envsift -C {folder} setup`")
            }
            (folder, name) => format!("`envsift -C {folder} setup {name}`"),
        })
        .take(MAX_LISTED)
        .collect();
    let error = CliError::Usage(format!("there is no {} in {place}", EXAMPLE_FILES[0]));
    if commands.is_empty() {
        return error.next_step("create one that lists every variable");
    }
    error
        .why("the example files of this project have other names or are in other folders")
        .next_step(format!("run one of these:\n{}", commands.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_target_from_the_example() {
        let target = |path: &str| without_ending(Path::new(path));
        assert_eq!(
            target("apps/web/.env.example"),
            Some(PathBuf::from("apps/web/.env"))
        );
        assert_eq!(
            target(".env.appStore.example"),
            Some(PathBuf::from(".env.appStore"))
        );
        assert_eq!(target(".env.local"), None);
    }

    #[test]
    fn names_files_relative_to_the_project() {
        let root = Path::new("project");
        assert_eq!(relative(root, &root.join("apps").join(".env")), "apps/.env");
        assert_eq!(relative(Path::new("."), Path::new("./.env")), ".env");
        assert_eq!(relative(root, Path::new("other/.env")), "other/.env");
        let app = Path::new("/work/shop/apps/web");
        assert_eq!(relative(app, Path::new("/work/shop/.env")), "../../.env");
        assert_eq!(relative(app, app), "");
        assert_eq!(relative(app, Path::new("/tmp/.env")), "/tmp/.env");
        assert!(is_inside(Path::new("."), Path::new("./.env")));
        assert!(!is_inside(Path::new("."), Path::new("./../other/.env")));
    }
}
