//! Finding the example file that `envsift setup` fills in, and the file to write.

use std::path::{Component, Path, PathBuf};

use envsift_core::envfiles;
use envsift_core::schema::{self, Schema};

use super::SetupArgs;
use crate::commands::Context;
use crate::error::CliError;
use crate::share::files::{read_optional, resolve};

/// Example files, in the order they are looked for.
pub const EXAMPLE_FILES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// Schema file read on top of the example file.
pub const SCHEMA_FILE: &str = ".env.schema";

/// The file `setup` writes when nothing else is asked for.
const TARGET_FILE: &str = ".env";

/// Endings of files that are templates and get committed.
const TEMPLATE_ENDINGS: &[&str] = &[".example", ".sample", ".template", ".dist", ".schema"];

/// Most other example files listed when the default one is missing.
const MAX_LISTED: usize = 8;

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

/// Reads the example file (or the one the user names) and works out which file to write.
pub fn load(ctx: &Context, args: &SetupArgs) -> Result<Template, CliError> {
    let (name, default_target, files) = if let Some(path) = &args.example {
        let name = path.display().to_string();
        let source = resolve(ctx, path);
        let text = std::fs::read_to_string(&source)
            .map_err(|error| CliError::io(format!("reading {name}"), error))?;
        let parsed = parse(&name, &text);
        (name.clone(), without_ending(&source), vec![(name, parsed)])
    } else {
        let files: Vec<(String, Schema)> = schema_files(&ctx.root)?
            .into_iter()
            .map(|(name, schema)| (name.to_owned(), schema))
            .collect();
        let Some((name, _)) = files.first() else {
            return Err(no_example(ctx));
        };
        (name.clone(), Some(ctx.root.join(TARGET_FILE)), files)
    };
    let target = args.out.as_deref().map(|path| resolve(ctx, path));
    let target = target.or(default_target).ok_or_else(|| {
        CliError::Usage(format!("{name} does not end in .example"))
            .next_step("say which file to write with `--out`")
    })?;
    if without_ending(&target).is_some() {
        return Err(CliError::Usage(format!(
            "{} is an example file that people commit",
            relative(&ctx.root, &target)
        ))
        .next_step("write the values to another file"));
    }

    let mut warnings = Vec::new();
    let mut schema = Schema::default();
    for (file, parsed) in files {
        warnings.extend(
            parsed
                .warnings
                .iter()
                .map(|warning| format!("{file}:{}: {}", warning.line, warning.message)),
        );
        schema.merge(parsed);
    }
    Ok(Template {
        name,
        target,
        schema,
        warnings,
    })
}

/// The command that sets up the same file again.
pub fn command(ctx: &Context, args: &SetupArgs) -> String {
    let mut parts = vec!["envsift".to_owned()];
    if ctx.root != Path::new(".") {
        parts.extend(["-C".to_owned(), ctx.root.display().to_string()]);
    }
    parts.push("setup".to_owned());
    if let Some(example) = &args.example {
        parts.push(example.display().to_string());
    }
    if let Some(out) = &args.out {
        parts.extend(["--out".to_owned(), out.display().to_string()]);
    }
    parts.join(" ")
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
fn without_ending(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let base = TEMPLATE_ENDINGS
        .iter()
        .find_map(|ending| name.strip_suffix(ending))
        .filter(|base| !base.is_empty())?;
    Some(path.with_file_name(base))
}

/// `path` relative to `root` with `/` separators, or as it is when it is somewhere else.
pub fn relative(root: &Path, path: &Path) -> String {
    let Ok(inside) = path.strip_prefix(root) else {
        return path.display().to_string();
    };
    let parts: Vec<String> = inside
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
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
fn no_example(ctx: &Context) -> CliError {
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
            ("", name) => format!("`envsift setup {name} --out {TARGET_FILE}`"),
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
        assert!(is_inside(Path::new("."), Path::new("./.env")));
        assert!(!is_inside(Path::new("."), Path::new("./../other/.env")));
    }
}
