//! Which platforms deploy the apps of a repository, and what in the repository says so.

use envsift_core::workspace::App;
use serde_json::Value;

use super::local;
use super::providers::{Lookup, Provider, Target, github_repository, read_wrangler};
use crate::commands::project::{Project, label};

/// An app on a platform.
#[derive(Debug)]
pub struct Link<'a> {
    /// The platform.
    pub provider: Provider,
    /// The app whose variables have to be there. `None` for every app of the repository.
    pub app: Option<&'a App>,
    /// Folder with the link, relative to the root, `""` for the root itself.
    pub dir: String,
    /// The file or variable that names the project on the platform.
    pub found_in: String,
    /// The project there, or what to do before envsift knows it.
    pub target: Result<Target, String>,
}

impl Link<'_> {
    /// The app as output names it.
    pub fn label(&self) -> &str {
        self.app.map_or(".", label)
    }
}

/// What says that a folder is deployed on a platform, and the project there.
type Found = (String, Result<Target, String>);

/// A folder of the repository and what envsift knows about it.
struct Folder<'a> {
    lookup: &'a Lookup<'a>,
    /// Relative to the root, `""` for the root itself.
    dir: &'a str,
    /// Whether variables such as `VERCEL_PROJECT_ID` are about this folder.
    is_main: bool,
}

/// Every link of the apps to look at, sorted by app. `here` is the folder the user is in, relative
/// to the root, and `asked` are the platforms the user named.
pub fn find<'a>(
    project: &'a Project,
    here: &str,
    lookup: &Lookup<'_>,
    asked: &[Provider],
) -> Vec<Link<'a>> {
    let apps = &project.inventory.workspace.apps;
    let mut real = apps.iter().filter(|app| app.is_app);
    let only = real.next().filter(|_| real.next().is_none());
    let mut links = Vec::new();
    for app in apps {
        // The app to look at or the only one, which a link at the root is about too.
        let main = project.app().or(only);
        let is_main = main.map_or(app.dir.is_empty(), |main| main.dir == app.dir);
        if !is_main && (project.app().is_some() || app.dir.is_empty()) {
            continue;
        }
        let mut dirs = vec![app.dir.as_str()];
        if is_main && project.app().is_some() {
            dirs.insert(0, here);
        }
        if is_main {
            dirs.push("");
        }
        let folders = dirs.into_iter().map(|dir| Folder {
            lookup,
            dir,
            is_main,
        });
        let folders: Vec<Folder<'_>> = folders.collect();
        for provider in Provider::ALL {
            let found = folders
                .iter()
                .filter_map(|folder| Some((folder.dir.to_owned(), folder.find(provider)?)));
            // A real link counts more than a config file without one.
            let best = found.min_by_key(|(_, (_, target))| target.is_err());
            if let Some((dir, (found_in, target))) = best {
                links.push(Link {
                    provider,
                    // The root of a repository with several apps runs the code of all of them.
                    app: Some(app).filter(|app| app.is_app || !app.dir.is_empty()),
                    dir,
                    found_in,
                    target,
                });
            }
        }
    }
    let is_whole = project.app().is_none_or(|app| app.dir.is_empty());
    let is_asked = asked.contains(&Provider::Github);
    if is_asked || (is_whole && !local::workflow_references(lookup.root).is_empty()) {
        links.push(github(lookup));
    }
    links
}

/// Workflows belong to the repository, not to one of its apps.
fn github<'a>(lookup: &Lookup<'_>) -> Link<'a> {
    let repository = github_repository(lookup.root, lookup.env);
    let hint = "add a GitHub `origin` remote, or set GITHUB_REPOSITORY=owner/repo";
    Link {
        provider: Provider::Github,
        app: None,
        dir: String::new(),
        found_in: ".github/workflows".to_owned(),
        target: repository.map(Target::new).ok_or_else(|| hint.to_owned()),
    }
}

impl Folder<'_> {
    fn find(&self, provider: Provider) -> Option<Found> {
        match provider {
            Provider::Vercel => self.vercel(),
            Provider::Netlify => self.netlify(),
            Provider::Cloudflare => self.cloudflare(),
            Provider::Railway => self.railway(),
            Provider::Fly => self.fly(),
            Provider::Github => None,
        }
    }

    /// `name` in the folder, relative to the root.
    fn path(&self, name: &str) -> String {
        if self.dir.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.dir)
        }
    }

    /// The first of the files that exists.
    fn first_file(&self, names: &[&str]) -> Option<String> {
        let mut paths = names.iter().map(|name| self.path(name));
        paths.find(|path| self.lookup.root.join(path).is_file())
    }

    /// A variable that names the project, when it is about this folder.
    fn var(&self, name: &str) -> Option<Found> {
        let id = self.lookup.var(name).filter(|_| self.is_main)?;
        Some((name.to_owned(), Ok(Target::new(id))))
    }

    fn vercel(&self) -> Option<Found> {
        if let Some((found_in, Ok(target))) = self.var("VERCEL_PROJECT_ID") {
            let account = self.lookup.var("VERCEL_ORG_ID");
            return Some((found_in, Ok(Target { account, ..target })));
        }
        if let Some(path) = self.first_file(&[".vercel/project.json"]) {
            let target = vercel_project(&self.lookup.read(&path)?);
            let hint = || format!("{path} names no project; run `vercel link` again");
            return Some((path.clone(), target.ok_or_else(hint)));
        }
        let repo = ".vercel/repo.json";
        let target = self.lookup.read(repo);
        if let Some(target) = target.and_then(|text| vercel_repo_project(&text, self.dir)) {
            return Some((repo.to_owned(), Ok(target)));
        }
        let path = self.first_file(&["vercel.json"])?;
        Some((path, Err("run `vercel link`".to_owned())))
    }

    fn netlify(&self) -> Option<Found> {
        let state = || {
            let path = self.first_file(&[".netlify/state.json"])?;
            let state: Value = serde_json::from_str(&self.lookup.read(&path)?).ok()?;
            let id = state["siteId"].as_str()?.to_owned();
            Some((path, Ok(Target::new(id))))
        };
        let config = || {
            let path = self.first_file(&["netlify.toml"])?;
            let hint = "run `netlify link`, or set NETLIFY_SITE_ID";
            Some((path, Err(hint.to_owned())))
        };
        self.var("NETLIFY_SITE_ID").or_else(state).or_else(config)
    }

    fn cloudflare(&self) -> Option<Found> {
        let (path, wrangler) = read_wrangler(self.lookup, self.dir)?;
        let Some(id) = wrangler.name else {
            let hint = format!("give the project a `name` in {path}");
            return Some((path, Err(hint)));
        };
        let account = self.lookup.var("CLOUDFLARE_ACCOUNT_ID");
        let account = account.or(wrangler.account_id);
        let hint = || format!("set CLOUDFLARE_ACCOUNT_ID, or `account_id` in {path}");
        let target = account.ok_or_else(hint).map(|account| Target {
            account: Some(account),
            is_pages: wrangler.is_pages,
            ..Target::new(id)
        });
        Some((path, target))
    }

    /// The token knows the project.
    fn railway(&self) -> Option<Found> {
        let path = self.first_file(&["railway.json", "railway.toml"]);
        let has_token = || {
            let token = self.lookup.token(Provider::Railway);
            token
                .filter(|_| self.is_main)
                .map(|_| "RAILWAY_TOKEN".to_owned())
        };
        Some((path.or_else(has_token)?, Ok(Target::default())))
    }

    fn fly(&self) -> Option<Found> {
        self.var("FLY_APP").or_else(|| {
            let path = self.first_file(&["fly.toml"])?;
            let config: Option<toml::Table> = toml::from_str(&self.lookup.read(&path)?).ok();
            let app = config.and_then(|config| Some(config.get("app")?.as_str()?.to_owned()));
            let hint = || format!("give the app a name in {path}, or set FLY_APP");
            Some((path.clone(), app.map(Target::new).ok_or_else(hint)))
        })
    }
}

/// The project in `.vercel/project.json`, which `vercel link` writes.
fn vercel_project(text: &str) -> Option<Target> {
    let project: Value = serde_json::from_str(text).ok()?;
    Some(Target {
        id: project["projectId"].as_str()?.to_owned(),
        name: project["projectName"].as_str().map(str::to_owned),
        account: project["orgId"].as_str().map(str::to_owned),
        ..Target::default()
    })
}

/// The project of a folder in `.vercel/repo.json`, which `vercel link --repo` writes.
fn vercel_repo_project(text: &str, dir: &str) -> Option<Target> {
    let repo: Value = serde_json::from_str(text).ok()?;
    let mut projects = repo["projects"].as_array()?.iter();
    let project = projects.find(|project| {
        let directory = project["directory"].as_str().unwrap_or(".");
        let directory = directory.trim_start_matches("./").trim_end_matches('/');
        directory == dir || (directory == "." && dir.is_empty())
    })?;
    // Older files have one team for all projects.
    let account = project["orgId"].as_str().or_else(|| repo["orgId"].as_str());
    Some(Target {
        id: project["id"].as_str()?.to_owned(),
        name: project["name"].as_str().map(str::to_owned),
        account: account.map(str::to_owned),
        ..Target::default()
    })
}
