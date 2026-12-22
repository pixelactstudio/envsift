//! The repository a command looks at: every app, or the one the user is in or asked for.

use std::path::Path;

use clap::Args;
use envsift_core::envfiles::EnvFilesError;
pub use envsift_core::inventory::label;
use envsift_core::inventory::{Inventory, InventoryError, Reader};
use envsift_core::scanner::ScanError;
use envsift_core::suggest::suggestions;
use envsift_core::workspace::{App, Workspace};

use super::Context;
use crate::error::CliError;
use crate::ui::Spinner;

/// `--app`, for commands that can look at one app of a repository.
#[derive(Debug, Clone, Default, Args)]
pub struct AppArg {
    /// Look at one app of the repository, by name or folder.
    #[arg(long, value_name = "NAME|DIR")]
    pub app: Option<String>,
}

/// A repository and the app to look at.
#[derive(Debug, Clone)]
pub struct Project {
    /// Every variable of the repository.
    pub inventory: Inventory,
    /// Position of the app in `workspace.apps`. `None` means all of them.
    focus: Option<usize>,
}

impl Project {
    /// Reads the repository around the project root. Without `--app`, the current folder decides:
    /// inside an app only that app counts, above them all do.
    pub fn read(ctx: &Context, arg: &AppArg) -> Result<Self, CliError> {
        let spinner = Spinner::start(ctx.output, "Reading the project");
        let inventory = Inventory::read(&ctx.root).map_err(inventory_error)?;
        drop(spinner);
        Self::focused(inventory, &ctx.root, arg.app.as_deref())
    }

    /// A repository that was read already, with the app called `name`, or the one around `folder`.
    pub fn focused(
        inventory: Inventory,
        folder: &Path,
        name: Option<&str>,
    ) -> Result<Self, CliError> {
        let workspace = &inventory.workspace;
        let app = match name {
            Some(name) => Some(find_app(workspace, name)?),
            None => workspace.app_at(folder),
        };
        let focus = app.and_then(|app| workspace.apps.iter().position(|it| it.dir == app.dir));
        Ok(Self { inventory, focus })
    }

    /// A repository that was read already, with all of its apps.
    pub fn whole(inventory: Inventory) -> Self {
        Self {
            inventory,
            focus: None,
        }
    }

    /// The app to look at, or `None` for all of them.
    pub fn app(&self) -> Option<&App> {
        let apps = &self.inventory.workspace.apps;
        self.focus.map(|position| &apps[position])
    }

    /// The apps that read `name`, or the one to look at. A library counts only when no app reads
    /// the name, because nobody runs it by itself.
    pub fn readers(&self, name: &str) -> Vec<Reader<'_>> {
        self.inventory.readers_in(self.app(), name)
    }

    /// Whether the app to look at runs the code in `file`. Always true for all of them.
    pub fn is_in_focus(&self, file: &str) -> bool {
        let owner = self.inventory.workspace.app_for_path(file);
        match (self.app(), owner) {
            (Some(app), Some(owner)) => self.inventory.runs(app, owner),
            _ => true,
        }
    }

    /// Whether the repository has more than one app or package, so that output has to say which
    /// one it is about.
    pub fn has_many(&self) -> bool {
        self.inventory.workspace.apps.len() > 1
    }
}

/// The app with this name or folder.
pub fn find_app<'a>(workspace: &'a Workspace, name: &str) -> Result<&'a App, CliError> {
    let app = workspace.app(name);
    app.ok_or_else(|| unknown_app(name, workspace))
}

fn unknown_app(name: &str, workspace: &Workspace) -> CliError {
    let apps = &workspace.apps;
    let error = CliError::Usage(format!("there is no app `{name}`"));
    let similar = suggestions(name, apps.iter().map(label), 2);
    if !similar.is_empty() {
        let similar: Vec<String> = similar.iter().map(|dir| format!("`{dir}`")).collect();
        return error.next_step(format!("did you mean {}?", similar.join(" or ")));
    }
    let known: Vec<&str> = apps.iter().filter(|app| app.is_app).map(label).collect();
    if known.is_empty() {
        return error.why("this repository has only one project");
    }
    error.why(format!("the apps here are {}", known.join(", ")))
}

/// Errors from reading a repository as CLI errors. A bad root is a usage error.
// Takes the error by value to serve as a `map_err` callback.
#[allow(clippy::needless_pass_by_value)]
pub fn inventory_error(error: InventoryError) -> CliError {
    match error {
        InventoryError::EnvFiles(EnvFilesError::NotADirectory(_))
        | InventoryError::Scan(ScanError::NotADirectory(_)) => CliError::Usage(error.to_string()),
    }
}
