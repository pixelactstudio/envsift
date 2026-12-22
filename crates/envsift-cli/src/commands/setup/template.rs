//! Finding the example file that `envsift setup` fills in, and the file to write.

use std::path::{Path, PathBuf};

use envsift_core::envfiles::{self, EnvFile, environment_of, main_example};
use envsift_core::parser::Document;
use envsift_core::quote::quote_name;
use envsift_core::schema::{self, Schema};

use crate::commands::Context;
use crate::error::CliError;
use crate::share::files::{read_optional, relative};

/// What people call the example file. [`example_file`] finds the other spellings too.
pub const EXAMPLE_FILE: &str = ".env.example";

/// Schema file read on top of the example file.
pub const SCHEMA_FILE: &str = ".env.schema";

/// What stands between the words of a file name: `.env.example`, `.env-example`, `.env_example`.
const SEPARATORS: [char; 3] = ['.', '-', '_'];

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
    /// Whether there is no such file, so that the variables are what the code reads.
    pub is_from_code: bool,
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
            name: files
                .first()
                .map(|(name, _)| name.clone())
                .unwrap_or_default(),
            target,
            schema,
            warnings,
            is_from_code: false,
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

/// The example file for `.env` in a folder: `.env.example`, `.env.sample`, `env.example`, ...
pub fn example_file(root: &Path) -> Option<String> {
    let names = std::fs::read_dir(root).ok()?.flatten();
    let files: Vec<EnvFile> = names
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != SCHEMA_FILE)
        .filter(|name| without_ending(Path::new(name)) == Some(PathBuf::from(".env")))
        .map(|name| EnvFile {
            environment: environment_of(&name),
            path: name,
            link_to: None,
            document: Document::default(),
            gitignored: false,
            tracked: false,
        })
        .collect();
    main_example(&files).map(|file| file.path.clone())
}

/// The example file and `.env.schema`, each parsed, in that order.
fn schema_files(root: &Path) -> Result<Vec<(String, Schema)>, CliError> {
    let mut files = Vec::new();
    for name in example_file(root)
        .into_iter()
        .chain([SCHEMA_FILE.to_owned()])
    {
        if let Some(text) = read_optional(&root.join(&name))? {
            let schema = parse(&name, &text);
            files.push((name, schema));
        }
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

/// The file a template stands for: `.env.appStore` for `.env.appStore.example`, `.env` for
/// `env.example` and `.example.env`. `None` for a file that is not a template.
pub fn without_ending(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if environment_of(name) != "example" {
        return None;
    }
    let base = if let Some(label) = name.strip_suffix(".env") {
        let kept = label.rsplit_once(SEPARATORS).map_or("", |(kept, _)| kept);
        format!("{kept}.env")
    } else {
        let (base, _) = name.rsplit_once(SEPARATORS)?;
        let after = base.strip_prefix("env");
        if after.is_some_and(|rest| rest.is_empty() || rest.starts_with(SEPARATORS)) {
            format!(".{base}")
        } else {
            base.to_owned()
        }
    };
    (!base.is_empty()).then(|| path.with_file_name(base))
}

/// The commands for example files that `setup` only fills in when somebody names them, because
/// they have other names or are in other folders.
pub fn other_examples(ctx: &Context) -> Vec<String> {
    let mut files = envfiles::discover(&ctx.root).unwrap_or_default();
    // The nearest folders first, and `.env.dev.example` before `.env.dev-azure.example`.
    files.sort_by_key(|file| {
        let folders = file.path.matches('/').count();
        (folders, file.directory().to_owned(), file.path.len())
    });
    files
        .iter()
        .filter(|file| without_ending(Path::new(file.file_name())).is_some())
        .filter_map(|file| {
            let name = quote_name(file.file_name())?;
            if file.directory().is_empty() {
                return Some(format!("`envsift setup {name} --out .env`"));
            }
            let folder = quote_name(file.directory())?;
            Some(if name == EXAMPLE_FILE {
                format!("`envsift -C {folder} setup`")
            } else {
                format!("`envsift -C {folder} setup {name}`")
            })
        })
        .take(MAX_LISTED)
        .collect()
}

/// Says that there is no example file, with the commands for other ones.
pub fn no_example(ctx: &Context, others: &[String]) -> CliError {
    let place = if ctx.root == Path::new(".") {
        "this folder".to_owned()
    } else {
        ctx.root.display().to_string()
    };
    let error = CliError::Usage(format!("there is no {EXAMPLE_FILE} in {place}"));
    if others.is_empty() {
        return error
            .why("the code there reads no variables that you have to set")
            .next_step("run it in the folder of an app, or create an example file");
    }
    error
        .why("the example files of this project have other names or are in other folders")
        .next_step(format!("run one of these:\n{}", others.join("\n")))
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
        for name in [
            "env.example",
            ".example.env",
            ".env-template",
            ".env_example",
            "env-sample",
        ] {
            assert_eq!(target(name), Some(PathBuf::from(".env")), "{name}");
        }
        assert_eq!(
            target("docker.env.sample"),
            Some(PathBuf::from("docker.env"))
        );
    }

    #[test]
    fn finds_the_example_file_by_any_name() {
        let dir = tempfile::tempdir().unwrap();
        let add = |name: &str| std::fs::write(dir.path().join(name), "A=\n").unwrap();
        for name in [".env", ".env.schema", ".env.production.example"] {
            add(name);
        }
        assert_eq!(example_file(dir.path()), None);
        add("env.template");
        assert_eq!(example_file(dir.path()).as_deref(), Some("env.template"));
        add(".env.example");
        assert_eq!(example_file(dir.path()).as_deref(), Some(".env.example"));
    }
}
