//! Variable names on hosting platforms. Some of the APIs send values along; only the names are
//! kept.
//!
//! | Provider   | Token                        | Project                                       |
//! |------------|------------------------------|-----------------------------------------------|
//! | Vercel     | `VERCEL_TOKEN`               | `.vercel/project.json`, `.vercel/repo.json`   |
//! | Netlify    | `NETLIFY_AUTH_TOKEN`         | `.netlify/state.json` or `NETLIFY_SITE_ID`    |
//! | Cloudflare | `CLOUDFLARE_API_TOKEN`       | wrangler config (Pages project or Worker)     |
//! | Railway    | `RAILWAY_TOKEN` of a project | the token's project and environment           |
//! | Fly.io     | `FLY_API_TOKEN`              | `fly.toml` `app` or `FLY_APP`                 |
//! | GitHub     | `GITHUB_TOKEN` or `GH_TOKEN` | `GITHUB_REPOSITORY` or the `origin` remote    |
//!
//! API base URLs can be overridden for tests and self-hosted setups with `ENVSIFT_VERCEL_API`,
//! `ENVSIFT_NETLIFY_API`, `ENVSIFT_CLOUDFLARE_API`, `ENVSIFT_RAILWAY_API`, `ENVSIFT_FLY_API` and
//! `ENVSIFT_GITHUB_API` (or `GITHUB_API_URL`).

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::{Value, json};

use super::http::{Http, Method, Reply, expect_ok};
use super::links::Link;

/// A hosting platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Vercel.
    Vercel,
    /// Netlify.
    Netlify,
    /// Cloudflare Pages or Workers.
    Cloudflare,
    /// Railway.
    Railway,
    /// Fly.io.
    Fly,
    /// GitHub Actions secrets and variables.
    Github,
}

impl Provider {
    /// Every provider, in display order.
    pub const ALL: [Self; 6] = [
        Self::Vercel,
        Self::Netlify,
        Self::Cloudflare,
        Self::Railway,
        Self::Fly,
        Self::Github,
    ];

    /// Lowercase name, as in flags and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vercel => "vercel",
            Self::Netlify => "netlify",
            Self::Cloudflare => "cloudflare",
            Self::Railway => "railway",
            Self::Fly => "fly",
            Self::Github => "github",
        }
    }

    /// Display name.
    pub fn title(self) -> &'static str {
        match self {
            Self::Vercel => "Vercel",
            Self::Netlify => "Netlify",
            Self::Cloudflare => "Cloudflare",
            Self::Railway => "Railway",
            Self::Fly => "Fly.io",
            Self::Github => "GitHub",
        }
    }

    /// Environment variables that hold the token, in order of preference.
    pub fn token_envs(self) -> &'static [&'static str] {
        match self {
            Self::Vercel => &["VERCEL_TOKEN"],
            Self::Netlify => &["NETLIFY_AUTH_TOKEN"],
            Self::Cloudflare => &["CLOUDFLARE_API_TOKEN"],
            Self::Railway => &["RAILWAY_TOKEN"],
            Self::Fly => &["FLY_API_TOKEN"],
            Self::Github => &["GITHUB_TOKEN", "GH_TOKEN"],
        }
    }

    /// Which token to set, and where to get one that can read the names.
    pub fn token_hint(self) -> String {
        let source = match self {
            Self::Vercel => "https://vercel.com/account/settings/tokens",
            Self::Netlify => "https://app.netlify.com/user/applications",
            Self::Cloudflare => "https://dash.cloudflare.com/profile/api-tokens",
            Self::Railway => "the settings of the project, under Tokens",
            Self::Fly => "`fly tokens create readonly`",
            Self::Github => "`gh auth token`",
        };
        format!("set {} (from {source})", self.token_envs().join(" or "))
    }

    /// What is missing when nothing in the repository names a project.
    pub fn no_link(self) -> &'static str {
        match self {
            Self::Vercel => "no .vercel/project.json; run `vercel link`, or set VERCEL_PROJECT_ID",
            Self::Netlify => "no .netlify/state.json; run `netlify link`, or set NETLIFY_SITE_ID",
            Self::Cloudflare => "no wrangler.toml, wrangler.json or wrangler.jsonc",
            Self::Railway => "no railway.json and no RAILWAY_TOKEN",
            Self::Fly => "no fly.toml; run `fly launch`, or set FLY_APP",
            Self::Github => "no workflow uses a secret",
        }
    }

    fn api_env(self) -> &'static str {
        match self {
            Self::Vercel => "ENVSIFT_VERCEL_API",
            Self::Netlify => "ENVSIFT_NETLIFY_API",
            Self::Cloudflare => "ENVSIFT_CLOUDFLARE_API",
            Self::Railway => "ENVSIFT_RAILWAY_API",
            Self::Fly => "ENVSIFT_FLY_API",
            Self::Github => "ENVSIFT_GITHUB_API",
        }
    }

    fn default_api(self) -> &'static str {
        match self {
            Self::Vercel => "https://api.vercel.com",
            Self::Netlify => "https://api.netlify.com",
            Self::Cloudflare => "https://api.cloudflare.com",
            Self::Railway => "https://backboard.railway.com",
            Self::Fly => "https://api.machines.dev",
            Self::Github => "https://api.github.com",
        }
    }

    /// Variables the platform sets itself; they are never reported as extra.
    pub fn is_managed(self, name: &str) -> bool {
        let prefixes: &[&str] = match self {
            Self::Vercel => &["VERCEL_", "NEXT_PUBLIC_VERCEL_"],
            Self::Netlify => &["NETLIFY_"],
            Self::Cloudflare => &["CF_PAGES"],
            Self::Railway => &["RAILWAY_"],
            Self::Fly => &["FLY_"],
            Self::Github => &["GITHUB_", "ACTIONS_", "RUNNER_"],
        };
        prefixes.iter().any(|prefix| name.starts_with(prefix))
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A project, site, app, Worker or repository on a platform.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Target {
    /// How the API knows it. Empty when only the token does (Railway).
    pub id: String,
    /// What people call it, when that is something else.
    pub name: Option<String>,
    /// The team or account that owns it.
    pub account: Option<String>,
    /// Whether it is a Cloudflare Pages project and not a Worker.
    pub is_pages: bool,
}

impl Target {
    /// A target that is known by one name only.
    pub fn new(id: String) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }
}

/// The variables of one environment of a platform.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// Its name, when the platform has more than one.
    pub name: Option<String>,
    /// Variable names.
    pub names: BTreeSet<String>,
    /// Only the machines of developers use it, so it counts only when it is asked for.
    pub is_local: bool,
}

impl Environment {
    fn new(name: &str) -> Self {
        Self {
            name: Some(name.to_owned()),
            ..Self::default()
        }
    }
}

/// What one platform knows about a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Platform {
    /// The project as people know it.
    pub target: String,
    /// Its service, on Railway.
    pub service: Option<String>,
    /// Its environments, the most important one first.
    pub environments: Vec<Environment>,
    /// Names that other projects of the team use too. They are never too many here.
    pub shared: BTreeSet<String>,
    /// What people should know about the answer.
    pub notes: Vec<String>,
    /// Parts of it that gave no answer.
    pub errors: Vec<String>,
    /// Shared variables that the token may not read. Any of them can look missing.
    unread: Option<&'static str>,
}

/// What the providers need: the project root, environment lookups, the HTTP client and the
/// platform environment (`--env`).
pub struct Lookup<'a> {
    /// Root of the repository.
    pub root: &'a Path,
    /// Reads environment variables.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// HTTP client.
    pub http: &'a Http,
    /// Platform environment.
    pub environment: Option<&'a str>,
}

impl Lookup<'_> {
    /// An environment variable, unless it is blank.
    pub fn var(&self, name: &str) -> Option<String> {
        (self.env)(name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    /// The provider's token, if one is set.
    pub fn token(&self, provider: Provider) -> Option<String> {
        provider.token_envs().iter().find_map(|name| self.var(name))
    }

    /// The text of a file in the repository.
    pub fn read(&self, relative: &str) -> Option<String> {
        fs::read_to_string(self.root.join(relative)).ok()
    }

    fn base(&self, provider: Provider) -> String {
        let mut base = self.var(provider.api_env());
        if provider == Provider::Github {
            base = base.or_else(|| self.var("GITHUB_API_URL"));
        }
        base.unwrap_or_else(|| provider.default_api().to_owned())
            .trim_end_matches('/')
            .to_owned()
    }
}

/// Requests to one platform.
struct Api<'a> {
    http: &'a Http,
    provider: Provider,
    base: String,
    token: String,
}

impl Api<'_> {
    fn get(&self, path: &str) -> Result<Value, String> {
        let reply = self.reply(path)?;
        expect_ok(self.provider.title(), &reply)?;
        reply.json()
    }

    /// The same, or `None` when there is no such thing.
    fn find(&self, path: &str) -> Result<Option<Value>, String> {
        let reply = self.reply(path)?;
        if reply.status == 404 {
            return Ok(None);
        }
        expect_ok(self.provider.title(), &reply)?;
        reply.json().map(Some)
    }

    fn reply(&self, path: &str) -> Result<Reply, String> {
        // Fly.io has tokens that name their scheme.
        let auth = if self.token.starts_with("FlyV1 ") {
            self.token.clone()
        } else {
            format!("Bearer {}", self.token)
        };
        let mut headers = vec![("Authorization", auth.as_str())];
        if self.provider == Provider::Github {
            headers.push(("Accept", "application/vnd.github+json"));
            headers.push(("X-GitHub-Api-Version", "2022-11-28"));
        }
        let url = format!("{}{path}", self.base);
        self.http.request(Method::Get, &url, &headers, None)
    }
}

/// Reads the variable names of one project. `required` are the names it should have.
pub fn fetch(
    link: &Link<'_>,
    target: &Target,
    lookup: &Lookup<'_>,
    required: &BTreeSet<String>,
) -> Result<Platform, String> {
    let provider = link.provider;
    let api = Api {
        http: lookup.http,
        provider,
        base: lookup.base(provider),
        token: lookup.token(provider).unwrap_or_default(),
    };
    let wanted = lookup.environment;
    let platform = match provider {
        Provider::Vercel => vercel(&api, target, wanted),
        Provider::Netlify => netlify(&api, target, lookup, &link.dir),
        Provider::Cloudflare => cloudflare(&api, target, lookup, &link.dir),
        Provider::Railway => railway(&api, link, lookup),
        Provider::Fly => fly(&api, target, lookup, &link.dir),
        Provider::Github => github(&api, target, wanted, required),
    }?;
    let mut platform = select(platform, provider, wanted)?;
    let mut environments = platform.environments.iter();
    let lacks_names = environments.any(|it| !required.is_subset(&it.names));
    if let Some(what) = platform.unread.filter(|_| lacks_names) {
        let effect = "so a name from there can be listed as missing";
        let note = format!("{what} could not be read, {effect}");
        platform.notes.push(note);
    }
    Ok(platform)
}

/// Keeps the wanted environment, or the ones that are deployed and in use.
fn select(
    mut platform: Platform,
    provider: Provider,
    wanted: Option<&str>,
) -> Result<Platform, String> {
    let all = platform.environments.iter();
    let names: Vec<&str> = all.filter_map(|it| it.name.as_deref()).collect();
    let names = names.join(", ");
    let is_wanted = |it: &Environment| it.name.as_deref().is_none_or(|name| Some(name) == wanted);
    let mut is_first = true;
    let mut unused = Vec::new();
    platform.environments.retain(|it| {
        if wanted.is_some() {
            return is_wanted(it);
        }
        // Without names in it nobody uses it, but the first one is production.
        let is_used = is_first || !it.names.is_empty();
        is_first = false;
        if !is_used && !it.is_local {
            unused.extend(it.name.clone());
        }
        is_used && !it.is_local
    });
    if let (true, Some(wanted)) = (platform.environments.is_empty(), wanted) {
        let title = provider.title();
        return Err(format!(
            "{title} has no environment `{wanted}`, only {names}"
        ));
    }
    if !unused.is_empty() {
        let (title, unused) = (provider.title(), unused.join(" and "));
        let note = format!("{title} has no variables for {unused}, so nothing is compared there");
        platform.notes.push(note);
    }
    Ok(platform)
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// The items of a list, or none when it is something else.
fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The keys of an object.
fn keys(value: &Value) -> impl Iterator<Item = String> {
    let object = value.as_object().into_iter().flatten();
    object.map(|(key, _)| key.clone())
}

/// `text` as one part of a path in a URL. A repository decides what most of them are.
fn segment(text: &str) -> String {
    if text.chars().all(|c| c == '.') {
        // Another folder, and no name of anything.
        return "_".to_owned();
    }
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
    let parts = text.bytes().map(|byte| {
        if is_plain(byte) {
            char::from(byte).to_string()
        } else {
            format!("%{byte:02X}")
        }
    });
    parts.collect()
}

/// A TOML file as JSON, so that all config files are read the same way.
fn read_toml(lookup: &Lookup<'_>, path: &str) -> Option<Value> {
    let table: toml::Table = toml::from_str(&lookup.read(path)?).ok()?;
    serde_json::to_value(&table).ok()
}

/// `name` in a folder that is relative to the root.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

// ---------------------------------------------------------------------------------------------
// Vercel

/// The environments every project has. Development is what `vercel env pull` downloads.
const VERCEL_ENVIRONMENTS: &[&str] = &["production", "preview", "development"];

fn vercel(api: &Api<'_>, target: &Target, wanted: Option<&str>) -> Result<Platform, String> {
    let project = segment(&target.id);
    // Accounts of one person have no team.
    let team = target.account.as_deref();
    let team = team.filter(|id| id.starts_with("team_"));
    let query = team.map_or_else(String::new, |team| format!("?teamId={}", segment(team)));
    let own = vercel_list(api, &format!("/v10/projects/{project}/env{query}"), "envs")?;
    let mut unread = None;
    let shared = if team.is_some() {
        let shared = format!("/v1/env{query}&projectId={project}");
        vercel_list(api, &shared, "data").unwrap_or_else(|_| {
            unread = Some("The shared variables of the Vercel team");
            Value::Null
        })
    } else {
        Value::Null
    };
    let has_custom = [&own["envs"], &shared["data"]].iter().any(|list| {
        let mut entries = items(list).iter();
        entries.any(|it| !items(&it["customEnvironmentIds"]).is_empty())
    });
    let is_custom = wanted.is_some_and(|name| !VERCEL_ENVIRONMENTS.contains(&name));
    let mut errors = Vec::new();
    let custom = if has_custom || is_custom {
        let path = format!("/v9/projects/{project}/custom-environments{query}");
        match api.find(&path) {
            Ok(custom) => custom.unwrap_or_default(),
            Err(message) if is_custom => return Err(message),
            Err(message) => {
                errors.push(format!("the custom environments: {message}"));
                Value::Null
            }
        }
    } else {
        Value::Null
    };
    Ok(Platform {
        target: target.name.clone().unwrap_or_else(|| target.id.clone()),
        environments: vercel_environments(&own, &shared, &custom),
        shared: items(&shared["data"])
            .iter()
            .filter_map(|it| str_field(it, "key"))
            .map(str::to_owned)
            .collect(),
        errors,
        unread,
        ..Platform::default()
    })
}

/// Every page of a list of variables, as one object with the entries under `key`.
fn vercel_list(api: &Api<'_>, path: &str, key: &str) -> Result<Value, String> {
    let separator = if path.contains('?') { '&' } else { '?' };
    let mut entries = Vec::new();
    let mut page = api.get(path)?;
    for _ in 0..50 {
        entries.extend_from_slice(items(&page[key]));
        let Some(next) = page["pagination"]["next"].as_u64() else {
            return Ok(json!({ key: entries }));
        };
        page = api.get(&format!("{path}{separator}until={next}"))?;
    }
    Err("Vercel did not come to the end of its list of variables".to_owned())
}

/// `own` are the variables of the project, `shared` those of its team and `custom` the environments
/// that somebody added.
fn vercel_environments(own: &Value, shared: &Value, custom: &Value) -> Vec<Environment> {
    // What a variable calls each environment.
    let mut found: Vec<(&str, Environment)> = VERCEL_ENVIRONMENTS
        .iter()
        .map(|&name| (name, Environment::new(name)))
        .collect();
    found[2].1.is_local = true;
    for environment in items(&custom["environments"]) {
        let slug = str_field(environment, "slug").map(Environment::new);
        found.extend(str_field(environment, "id").zip(slug));
    }
    let entries = items(&own["envs"]).iter().chain(items(&shared["data"]));
    for entry in entries {
        // A value for one git branch is not there for the others.
        let Some(key) = str_field(entry, "key").filter(|_| entry["gitBranch"].is_null()) else {
            continue;
        };
        let is_everywhere = entry["applyToAllCustomEnvironments"] == Value::Bool(true);
        for (position, (id, environment)) in found.iter_mut().enumerate() {
            let lists = [&entry["target"], &entry["customEnvironmentIds"]];
            let mut listed = lists.iter().flat_map(|list| items(list));
            let is_custom = position >= VERCEL_ENVIRONMENTS.len();
            if listed.any(|it| it.as_str() == Some(*id))
                || entry["target"].as_str() == Some(*id)
                || (is_custom && is_everywhere)
            {
                environment.names.insert(key.to_owned());
            }
        }
    }
    found.into_iter().map(|(_, it)| it).collect()
}

// ---------------------------------------------------------------------------------------------
// Netlify

fn netlify(
    api: &Api<'_>,
    target: &Target,
    lookup: &Lookup<'_>,
    dir: &str,
) -> Result<Platform, String> {
    let site = segment(&target.id);
    let details = api.get(&format!("/api/v1/sites/{site}"))?;
    let account = str_field(&details, "account_id")
        .or_else(|| str_field(&details, "account_slug"))
        .ok_or("Netlify did not say which account owns the site")?;
    let path = format!("/api/v1/accounts/{}/env", segment(account));
    let own = api.get(&format!("{path}?site_id={site}"))?;
    let mut unread = None;
    let team = api.get(&path).unwrap_or_else(|_| {
        unread = Some("The shared variables of the Netlify team");
        Value::Null
    });
    let config = read_toml(lookup, &join(dir, "netlify.toml")).unwrap_or_default();
    Ok(Platform {
        target: str_field(&details, "name").unwrap_or(&target.id).to_owned(),
        environments: netlify_environments(&own, &team, &config),
        shared: items(&team)
            .iter()
            .filter_map(|it| str_field(it, "key"))
            .map(str::to_owned)
            .collect(),
        unread,
        ..Platform::default()
    })
}

/// `own` are the variables of the site, `team` those of its team and `config` is `netlify.toml`,
/// which can set variables too. `dev` is what `netlify dev` uses.
fn netlify_environments(own: &Value, team: &Value, config: &Value) -> Vec<Environment> {
    let contexts = ["production", "deploy-preview", "branch-deploy", "dev"];
    let environments = contexts.into_iter().map(|name| {
        let mut environment = Environment::new(name);
        environment.is_local = name == "dev";
        for entry in items(own).iter().chain(items(team)) {
            let mut contexts = items(&entry["values"])
                .iter()
                .filter_map(|value| str_field(value, "context"));
            if contexts.any(|context| context == name || context == "all") {
                environment
                    .names
                    .extend(str_field(entry, "key").map(str::to_owned));
            }
        }
        let tables = [&config["build"], &config["context"][name]];
        for table in tables {
            environment.names.extend(keys(&table["environment"]));
        }
        environment
    });
    environments.collect()
}

// ---------------------------------------------------------------------------------------------
// Cloudflare

/// The parts of a wrangler config that matter here.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wrangler {
    /// Name of the Worker or the Pages project.
    pub name: Option<String>,
    /// The account it belongs to.
    pub account_id: Option<String>,
    /// Whether it is a Pages project.
    pub is_pages: bool,
    /// Names that a deployment sets from the config.
    vars: BTreeSet<String>,
    environments: Vec<WranglerEnvironment>,
}

/// `[env.staging]`: a Worker of its own, `shop-staging` unless it has another name. It does not
/// get the variables of the others.
#[derive(Debug, Default, PartialEq, Eq)]
struct WranglerEnvironment {
    name: String,
    worker: Option<String>,
    vars: BTreeSet<String>,
}

/// The wrangler config in a folder, with its path.
pub fn read_wrangler(lookup: &Lookup<'_>, dir: &str) -> Option<(String, Wrangler)> {
    let path = join(dir, "wrangler.toml");
    if let Some(value) = read_toml(lookup, &path) {
        return Some((path, wrangler_from(&value)));
    }
    ["wrangler.jsonc", "wrangler.json"].iter().find_map(|name| {
        let path = join(dir, name);
        let text = strip_json_comments(&lookup.read(&path)?);
        let value: Value = serde_json::from_str(&text).ok()?;
        Some((path, wrangler_from(&value)))
    })
}

fn wrangler_from(value: &Value) -> Wrangler {
    let environments = value["env"].as_object().into_iter().flatten();
    let environments = environments.map(|(name, config)| WranglerEnvironment {
        name: name.clone(),
        worker: str_field(config, "name").map(str::to_owned),
        vars: keys(&config["vars"]).collect(),
    });
    Wrangler {
        name: str_field(value, "name").map(str::to_owned),
        account_id: str_field(value, "account_id").map(str::to_owned),
        is_pages: value.get("pages_build_output_dir").is_some(),
        vars: keys(&value["vars"]).collect(),
        environments: environments.collect(),
    }
}

/// Removes `//` line comments and `/* */` block comments outside strings (JSONC).
fn strip_json_comments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            output.push(c);
            if c == '\\' {
                output.extend(chars.next());
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        let next = chars.peek().copied();
        match (c, next) {
            ('"', _) => {
                in_string = true;
                output.push(c);
            }
            ('/', Some('/')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        output.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = '\0';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            _ => output.push(c),
        }
    }
    output
}

fn cloudflare(
    api: &Api<'_>,
    target: &Target,
    lookup: &Lookup<'_>,
    dir: &str,
) -> Result<Platform, String> {
    let wrangler = read_wrangler(lookup, dir).map(|(_, wrangler)| wrangler);
    let wrangler = wrangler.unwrap_or_default();
    let account = segment(target.account.as_deref().unwrap_or_default());
    let base = format!("/client/v4/accounts/{account}");
    let mut platform = Platform {
        target: target.id.clone(),
        ..Platform::default()
    };
    if wrangler.is_pages {
        let path = format!("{base}/pages/projects/{}", segment(&target.id));
        let project = cloudflare_result(api.get(&path)?)?;
        platform.environments = pages_environments(&project, &wrangler);
        return Ok(platform);
    }
    for (mut environment, worker) in workers(&target.id, &wrangler, lookup.environment) {
        let path = format!("{base}/workers/scripts/{}/settings", segment(&worker));
        let settings = api.find(&path);
        match settings.and_then(|body| body.map(cloudflare_result).transpose()) {
            Ok(Some(settings)) => {
                environment.names.extend(worker_names(&settings));
                platform.environments.push(environment);
            }
            Ok(None) => {
                let note = format!("The Worker {worker} is not deployed yet");
                platform.notes.push(note);
            }
            Err(message) => {
                let error = format!("the Worker {worker}: {message}");
                platform.errors.push(error);
            }
        }
    }
    if !platform.environments.is_empty() {
        return Ok(platform);
    }
    let reasons = if platform.errors.is_empty() {
        platform.notes
    } else {
        platform.errors
    };
    Err(reasons.join("; "))
}

/// The Workers to ask, one for each environment, with the names that the config sets.
fn workers(name: &str, wrangler: &Wrangler, wanted: Option<&str>) -> Vec<(Environment, String)> {
    let top = Environment {
        names: wrangler.vars.clone(),
        ..Environment::default()
    };
    let known = wrangler.environments.iter().map(|it| {
        let environment = Environment {
            names: it.vars.clone(),
            ..Environment::new(&it.name)
        };
        let worker = it.worker.clone();
        let worker = worker.unwrap_or_else(|| format!("{name}-{}", it.name));
        (environment, worker)
    });
    match wanted {
        Some(wanted) => {
            let mut known = known.filter(|(it, _)| it.name.as_deref() == Some(wanted));
            let unknown = || (Environment::new(wanted), format!("{name}-{wanted}"));
            vec![known.next().unwrap_or_else(unknown)]
        }
        None => {
            let mut workers = vec![(top, name.to_owned())];
            workers.extend(known);
            workers
        }
    }
}

/// The variables and secrets among the bindings of a Worker.
fn worker_names(settings: &Value) -> BTreeSet<String> {
    let bindings = items(&settings["bindings"]).iter().filter(|binding| {
        let kind = str_field(binding, "type").unwrap_or_default();
        matches!(kind, "plain_text" | "secret_text" | "json")
    });
    bindings
        .filter_map(|binding| str_field(binding, "name"))
        .map(str::to_owned)
        .collect()
}

fn pages_environments(project: &Value, wrangler: &Wrangler) -> Vec<Environment> {
    let environments = ["production", "preview"].into_iter().map(|name| {
        let mut environment = Environment::new(name);
        let config = &project["deployment_configs"][name];
        environment.names.extend(keys(&config["env_vars"]));
        let own = wrangler.environments.iter().find(|it| it.name == name);
        let vars = own.map_or(&wrangler.vars, |own| &own.vars);
        environment.names.extend(vars.iter().cloned());
        environment
    });
    environments.collect()
}

/// The `result` of a Cloudflare API response, or its first error message.
fn cloudflare_result(mut body: Value) -> Result<Value, String> {
    if body["success"] == Value::Bool(false) {
        let message = body["errors"][0]["message"].as_str();
        let message = message.unwrap_or("unknown error");
        return Err(format!("Cloudflare: {message}"));
    }
    Ok(body.get_mut("result").map_or(Value::Null, Value::take))
}

// ---------------------------------------------------------------------------------------------
// Railway

const RAILWAY_TOKEN_QUERY: &str = "query { projectToken { projectId environmentId } }";
const RAILWAY_PROJECT_QUERY: &str = "query project($id: String!) { project(id: $id) { name \
                                     services { edges { node { id name } } } \
                                     environments { edges { node { id name } } } } }";
const RAILWAY_VARIABLES_QUERY: &str = "query vars($projectId: String!, $environmentId: String!, \
                                       $serviceId: String) { variables(projectId: $projectId, \
                                       environmentId: $environmentId, serviceId: $serviceId) }";

fn railway_query(api: &Api<'_>, query: &str, variables: &Value) -> Result<Value, String> {
    let url = format!("{}/graphql/v2", api.base);
    let body = json!({ "query": query, "variables": variables }).to_string();
    let headers = [("Project-Access-Token", api.token.as_str())];
    let mut reply = api.http.post_json("Railway", &url, &headers, &body)?;
    if let Some(message) = reply["errors"][0]["message"].as_str() {
        return Err(format!("Railway: {message}"));
    }
    Ok(reply.get_mut("data").map_or(Value::Null, Value::take))
}

fn railway(api: &Api<'_>, link: &Link<'_>, lookup: &Lookup<'_>) -> Result<Platform, String> {
    let ids = railway_query(api, RAILWAY_TOKEN_QUERY, &json!({}))?;
    let id = |name: &str| {
        let id = str_field(&ids["projectToken"], name).map(str::to_owned);
        id.ok_or("RAILWAY_TOKEN is not a project token")
    };
    let (project, environment) = (id("projectId")?, id("environmentId")?);
    let details = railway_query(api, RAILWAY_PROJECT_QUERY, &json!({ "id": project }))?;
    let details = &details["project"];
    let environments = railway_nodes(&details["environments"]);
    let mut all = environments.iter().copied();
    let (environment, name) = match lookup.environment {
        Some(wanted) => all
            .find(|(_, name)| *name == wanted)
            .ok_or_else(|| format!("Railway has no environment `{wanted}`"))?,
        None => all
            .find(|(id, _)| *id == environment)
            .unwrap_or((environment.as_str(), environment.as_str())),
    };
    let services = railway_nodes(&details["services"]);
    let wanted = lookup.var("RAILWAY_SERVICE_ID");
    let service = railway_service(&services, wanted.as_deref(), link)?;
    let variables = json!({
        "projectId": project,
        "environmentId": environment,
        "serviceId": service.map(|(id, _)| id),
    });
    let mut found = Environment::new(name);
    // The API sends the values too. The answer is gone at the end of this line.
    let data = railway_query(api, RAILWAY_VARIABLES_QUERY, &variables)?;
    found.names.extend(keys(&data["variables"]));
    Ok(Platform {
        target: str_field(details, "name").unwrap_or(&project).to_owned(),
        service: service.map(|(_, name)| name.to_owned()),
        environments: vec![found],
        ..Platform::default()
    })
}

/// The id and name of everything in a list of Railway's API.
fn railway_nodes(list: &Value) -> Vec<(&str, &str)> {
    let nodes = items(&list["edges"]).iter().map(|edge| &edge["node"]);
    nodes
        .filter_map(|node| Some((str_field(node, "id")?, str_field(node, "name")?)))
        .collect()
}

/// The service that runs the app: the wanted one, the only one, or the one with its name.
fn railway_service<'a>(
    services: &[(&'a str, &'a str)],
    wanted: Option<&str>,
    link: &Link<'_>,
) -> Result<Option<(&'a str, &'a str)>, String> {
    let is_app = |name: &str| {
        link.app.is_some_and(|app| {
            let folder = app.dir.rsplit('/').next().unwrap_or_default();
            app.name == name || folder == name
        })
    };
    let find = |is_match: &dyn Fn(&str, &str) -> bool| {
        let mut found = services.iter().filter(|(id, name)| is_match(id, name));
        found.next().copied()
    };
    let found = match wanted {
        Some(wanted) => find(&|id, name| id == wanted || name == wanted),
        None if services.len() < 2 => return Ok(services.first().copied()),
        None => find(&|_, name| is_app(name)),
    };
    let names: Vec<&str> = services.iter().map(|(_, name)| *name).collect();
    let names = names.join(", ");
    let hint = || format!("the project has the services {names}; set RAILWAY_SERVICE_ID to one");
    found.map(Some).ok_or_else(hint)
}

// ---------------------------------------------------------------------------------------------
// Fly.io

fn fly(api: &Api<'_>, target: &Target, lookup: &Lookup<'_>, dir: &str) -> Result<Platform, String> {
    let body = api.get(&format!("/v1/apps/{}/secrets", segment(&target.id)))?;
    let config = read_toml(lookup, &join(dir, "fly.toml")).unwrap_or_default();
    Ok(Platform {
        target: target.id.clone(),
        environments: vec![Environment {
            names: fly_names(&body, &config),
            ..Environment::default()
        }],
        ..Platform::default()
    })
}

/// The secrets of an app, and `[env]` of its config, which is deployed with it.
fn fly_names(body: &Value, config: &Value) -> BTreeSet<String> {
    let secrets = items(body).iter().chain(items(&body["secrets"]));
    let names = secrets.filter_map(|it| str_field(it, "name").or_else(|| str_field(it, "label")));
    let names = names.map(str::to_owned);
    names.chain(keys(&config["env"])).collect()
}

// ---------------------------------------------------------------------------------------------
// GitHub

/// `owner/repo` from `GITHUB_REPOSITORY` or the `origin` remote.
pub fn github_repository(root: &Path, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(repository) = env("GITHUB_REPOSITORY").filter(|repo| repo.contains('/')) {
        return Some(repository.trim().to_owned());
    }
    let output = Command::new("git")
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(root)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    repository_from_remote(String::from_utf8_lossy(&output.stdout).trim())
}

/// `owner/repo` from a GitHub remote URL (`https://github.com/o/r.git`, `git@github.com:o/r`).
pub fn repository_from_remote(remote: &str) -> Option<String> {
    let rest = remote
        .split_once("github.com/")
        .or_else(|| remote.split_once("github.com:"))
        .map(|(_, rest)| rest)?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let owner = parts.next().filter(|part| !part.is_empty())?;
    let repo = parts.next().filter(|part| !part.is_empty())?;
    Some(format!("{owner}/{repo}"))
}

/// The two lists GitHub has everywhere. The answers use the same words.
const GITHUB_KINDS: [&str; 2] = ["secrets", "variables"];

fn github(
    api: &Api<'_>,
    target: &Target,
    wanted: Option<&str>,
    required: &BTreeSet<String>,
) -> Result<Platform, String> {
    let parts: Vec<String> = target.id.split('/').map(segment).collect();
    let repository = format!("/repos/{}", parts.join("/"));
    let mut names = BTreeSet::new();
    let mut shared = BTreeSet::new();
    let mut is_complete = true;
    for kind in GITHUB_KINDS {
        let path = format!("{repository}/actions/{kind}");
        names.extend(github_names(api, &path, kind)?);
        let path = format!("{repository}/actions/organization-{kind}");
        match github_names(api, &path, kind) {
            Ok(found) => shared.extend(found),
            Err(_) => is_complete = false,
        }
    }
    let has_all = |shared: &BTreeSet<String>| {
        let mut required = required.iter();
        required.all(|name| names.contains(name) || shared.contains(name))
    };
    // A job can also get names from its environment.
    let environments = match wanted {
        Some(wanted) => vec![wanted.to_owned()],
        None if has_all(&shared) => Vec::new(),
        None => github_environments(api, &repository).unwrap_or_else(|_| {
            is_complete = false;
            Vec::new()
        }),
    };
    for environment in environments {
        for kind in GITHUB_KINDS {
            let path = format!("{repository}/environments/{}/{kind}", segment(&environment));
            match github_names(api, &path, kind) {
                Ok(found) => shared.extend(found),
                Err(message) if wanted.is_some() => return Err(message),
                Err(_) => is_complete = false,
            }
        }
    }
    let mut platform = Platform {
        target: target.id.clone(),
        ..Platform::default()
    };
    if !is_complete {
        platform.unread = Some("The secrets of the GitHub organization or its environments");
    }
    names.extend(shared.iter().cloned());
    platform.environments = vec![Environment {
        name: wanted.map(str::to_owned),
        names,
        is_local: false,
    }];
    platform.shared = shared;
    Ok(platform)
}

/// Every name in a list, over all of its pages.
fn github_names(api: &Api<'_>, path: &str, kind: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for page in 1..=10 {
        let body = api.get(&format!("{path}?per_page=100&page={page}"))?;
        let list = items(&body[kind]);
        let found = list.iter().filter_map(|item| str_field(item, "name"));
        names.extend(found.map(str::to_owned));
        if list.len() < 100 {
            break;
        }
    }
    Ok(names)
}

fn github_environments(api: &Api<'_>, repository: &str) -> Result<Vec<String>, String> {
    let body = api.get(&format!("{repository}/environments?per_page=100"))?;
    let names = items(&body["environments"]).iter();
    let names = names.filter_map(|it| str_field(it, "name"));
    Ok(names.map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer as the platform sends it, from `fixtures/platforms`.
    macro_rules! answer {
        ($name:literal) => {{
            let text = include_str!(concat!("../../../../../fixtures/platforms/", $name));
            serde_json::from_str::<Value>(text).unwrap()
        }};
    }

    /// `production: A B` for each environment.
    fn shown(environments: &[Environment]) -> Vec<String> {
        let shown = environments.iter().map(|it| {
            let names: Vec<&str> = it.names.iter().map(String::as_str).collect();
            format!("{}: {}", it.name.as_deref().unwrap_or("-"), names.join(" "))
        });
        shown.collect()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn reads_the_environments_of_vercel() {
        let own = answer!("vercel-project-env.json");
        let shared = answer!("vercel-shared-env.json");
        let custom = answer!("vercel-custom-environments.json");
        let environments = vercel_environments(&own, &shared, &custom);
        let expected = [
            "production: DATABASE_URL SENTRY_DSN STRIPE_KEY",
            // `BRANCH_ONLY` has a value for one branch.
            "preview: DATABASE_URL SENTRY_DSN",
            "development: DATABASE_URL",
            "staging: DATABASE_URL SENTRY_DSN",
        ];
        assert_eq!(shown(&environments), expected);
        assert!(environments[2].is_local);
        // An older answer: one environment as text, no custom ones.
        let old = json!({ "envs": [{ "key": "A", "target": "preview" }] });
        let old = vercel_environments(&old, &Value::Null, &Value::Null);
        let expected = ["production: ", "preview: A", "development: "];
        assert_eq!(shown(&old), expected);
    }

    #[test]
    fn reads_the_contexts_of_netlify() {
        let own = answer!("netlify-site-env.json");
        let team = answer!("netlify-team-env.json");
        let config: toml::Table = toml::from_str(
            "[build.environment]\nNODE_VERSION = \"22\"\n\
             [context.production.environment]\nHUGO_ENV = \"production\"\n",
        )
        .unwrap();
        let config = serde_json::to_value(&config).unwrap();
        assert_eq!(
            shown(&netlify_environments(&own, &team, &config)),
            [
                "production: DATABASE_URL HUGO_ENV NODE_VERSION SENTRY_DSN STRIPE_KEY",
                "deploy-preview: DATABASE_URL NODE_VERSION SENTRY_DSN",
                "branch-deploy: DATABASE_URL NODE_VERSION SENTRY_DSN",
                "dev: DATABASE_URL NODE_VERSION SENTRY_DSN STRIPE_KEY",
            ]
        );
    }

    #[test]
    fn reads_cloudflare() {
        let wrangler = wrangler_from(&json!({
            "name": "shop",
            "vars": { "REGION": "eu" },
            "env": {
                "staging": { "vars": { "REGION": "us", "DEBUG": "1" } },
                "production": { "name": "shop-live" }
            }
        }));
        let project = cloudflare_result(answer!("cloudflare-pages-project.json")).unwrap();
        let environments = shown(&pages_environments(&project, &wrangler));
        assert_eq!(environments[0], "production: DATABASE_URL STRIPE_KEY");
        assert_eq!(environments[1], "preview: DATABASE_URL REGION");
        let settings = cloudflare_result(answer!("cloudflare-worker-settings.json")).unwrap();
        // Bindings to a database or a bucket are no variables.
        assert_eq!(worker_names(&settings), set(&["REGION", "STRIPE_KEY"]));

        let asked = |wanted| -> Vec<String> {
            let workers = workers("shop", &wrangler, wanted).into_iter();
            let shown = workers.map(|(it, worker)| format!("{worker} {}", shown(&[it])[0]));
            shown.collect()
        };
        let live = "shop-live production: ";
        let staging = "shop-staging staging: DEBUG REGION";
        assert_eq!(asked(None), ["shop -: REGION", live, staging]);
        assert_eq!(asked(Some("production")), [live]);
        assert_eq!(asked(Some("other")), ["shop-other other: "]);

        let error = json!({ "success": false, "errors": [{ "message": "no such project" }] });
        let error = cloudflare_result(error).unwrap_err();
        assert_eq!(error, "Cloudflare: no such project");
    }

    #[test]
    fn picks_the_service_of_railway() {
        let details = answer!("railway-project.json");
        let project = &details["data"]["project"];
        let environments = [("env-1", "production"), ("env-2", "staging")];
        assert_eq!(railway_nodes(&project["environments"]), environments);
        let services = railway_nodes(&project["services"]);
        let link = Link {
            provider: Provider::Railway,
            app: None,
            dir: String::new(),
            found_in: "RAILWAY_TOKEN".to_owned(),
            target: Ok(Target::default()),
        };
        let pick = |wanted| railway_service(&services, wanted, &link);
        assert_eq!(pick(Some("worker")), Ok(Some(("svc-2", "worker"))));
        assert_eq!(pick(Some("svc-1")), Ok(Some(("svc-1", "web"))));
        let hint = "the project has the services web, worker; set RAILWAY_SERVICE_ID to one";
        assert_eq!(pick(None), Err(hint.to_owned()));
        let only = railway_service(&services[..1], None, &link);
        assert_eq!(only, Ok(Some(("svc-1", "web"))));
        assert_eq!(railway_service(&[], None, &link), Ok(None));
        let variables = &answer!("railway-variables.json")["data"]["variables"];
        let names: Vec<String> = keys(variables).collect();
        assert_eq!(names, ["DATABASE_URL", "PORT", "RAILWAY_SERVICE_NAME"]);
    }

    #[test]
    fn reads_the_secrets_of_fly() {
        let config = json!({ "app": "shop", "env": { "LOG_LEVEL": "info" } });
        let names = fly_names(&answer!("fly-secrets.json"), &config);
        assert_eq!(names, set(&["DATABASE_URL", "LOG_LEVEL", "STRIPE_KEY"]));
        // An older answer.
        let old = json!([{ "label": "A", "type": "secret" }]);
        assert_eq!(fly_names(&old, &Value::Null), set(&["A"]));
    }

    #[test]
    fn keeps_the_environments_that_count() {
        let environment = |name: &str, names: &[&str]| Environment {
            names: set(names),
            ..Environment::new(name)
        };
        let mut local = environment("development", &["A"]);
        local.is_local = true;
        let platform = Platform {
            environments: vec![
                environment("production", &[]),
                environment("preview", &[]),
                local,
            ],
            ..Platform::default()
        };
        let select = |wanted| select(platform.clone(), Provider::Vercel, wanted);
        let all = select(None).unwrap();
        assert_eq!(shown(&all.environments), ["production: "]);
        let note = "Vercel has no variables for preview, so nothing is compared there";
        assert_eq!(all.notes, [note]);
        let local = select(Some("development")).unwrap();
        assert_eq!(shown(&local.environments), ["development: A"]);
        let error = "Vercel has no environment `prod`, only production, preview, development";
        assert_eq!(select(Some("prod")), Err(error.to_owned()));
    }

    #[test]
    fn a_name_stays_one_part_of_a_url() {
        assert_eq!(segment("prj_a-1.b"), "prj_a-1.b");
        assert_eq!(segment("../x?y=1#z"), "..%2Fx%3Fy%3D1%23z");
        assert_eq!([segment(".."), segment("")], ["_", "_"]);
    }

    #[test]
    fn reads_github_remotes() {
        let cases = [
            ("https://github.com/acme/shop.git", Some("acme/shop")),
            ("git@github.com:acme/shop.git", Some("acme/shop")),
            ("ssh://git@github.com/acme/shop", Some("acme/shop")),
            ("https://gitlab.com/acme/shop.git", None),
            ("https://github.com/acme", None),
        ];
        for (remote, expected) in cases {
            assert_eq!(
                repository_from_remote(remote).as_deref(),
                expected,
                "{remote}"
            );
        }
    }

    #[test]
    fn strips_jsonc_comments() {
        let text = "{\n  // name\n  \"name\": \"a//b\", /* block */ \"x\": \"\\\"/*\"\n}";
        let value: Value = serde_json::from_str(&strip_json_comments(text)).unwrap();
        assert_eq!(value["name"], "a//b");
        assert_eq!(value["x"], "\"/*");
    }

    #[test]
    fn knows_platform_variables() {
        assert!(Provider::Vercel.is_managed("VERCEL_URL"));
        assert!(Provider::Fly.is_managed("FLY_REGION"));
        assert!(!Provider::Fly.is_managed("DATABASE_URL"));
        assert_eq!(Provider::ALL.len(), 6);
        assert_eq!(Provider::Github.token_envs(), ["GITHUB_TOKEN", "GH_TOKEN"]);
    }
}
