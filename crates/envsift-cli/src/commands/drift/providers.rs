//! Variable names on hosting platforms. Values are never requested where an API allows it, and
//! dropped right away where it does not (Railway).
//!
//! | Provider   | Token                              | Project                                     |
//! |------------|------------------------------------|---------------------------------------------|
//! | Vercel     | `VERCEL_TOKEN`                     | `.vercel/project.json`                      |
//! | Netlify    | `NETLIFY_AUTH_TOKEN`               | `.netlify/state.json` or `NETLIFY_SITE_ID`  |
//! | Cloudflare | `CLOUDFLARE_API_TOKEN`             | wrangler config (Pages project or Worker)   |
//! | Railway    | `RAILWAY_TOKEN` (project token)    | the token's project and environment         |
//! | Fly.io     | `FLY_API_TOKEN`                    | `fly.toml` `app` or `FLY_APP`               |
//! | GitHub     | `GITHUB_TOKEN` or `GH_TOKEN`       | `GITHUB_REPOSITORY` or the `origin` remote  |
//!
//! API base URLs can be overridden for tests and self-hosted setups with `ENVSIFT_VERCEL_API`,
//! `ENVSIFT_NETLIFY_API`, `ENVSIFT_CLOUDFLARE_API`, `ENVSIFT_RAILWAY_API`, `ENVSIFT_FLY_API` and
//! `ENVSIFT_GITHUB_API` (or `GITHUB_API_URL`).

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use super::http::Http;

/// A hosting platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

/// Variable names found on one platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    /// Which platform.
    pub provider: Provider,
    /// Project, site, app, Worker or repository the names belong to.
    pub target: String,
    /// Platform environment, when the names are limited to one.
    pub environment: Option<String>,
    /// Variable names.
    pub names: BTreeSet<String>,
}

/// What the providers need: the project root, environment lookups, the HTTP client and the
/// platform environment (`--env`).
pub struct Lookup<'a> {
    /// Project root.
    pub root: &'a Path,
    /// Reads environment variables.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// HTTP client.
    pub http: &'a Http,
    /// Platform environment.
    pub environment: Option<&'a str>,
}

impl Lookup<'_> {
    fn var(&self, name: &str) -> Option<String> {
        (self.env)(name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    /// The provider's token, if one is set.
    pub fn token(&self, provider: Provider) -> Option<String> {
        provider.token_envs().iter().find_map(|name| self.var(name))
    }

    fn require_token(&self, provider: Provider) -> Result<String, String> {
        self.token(provider).ok_or_else(|| {
            format!(
                "set {} to read {} variables",
                provider.token_envs().join(" or "),
                provider.title()
            )
        })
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

    fn read(&self, relative: &str) -> Option<String> {
        fs::read_to_string(self.root.join(relative)).ok()
    }
}

/// Reads the variable names of one platform.
pub fn fetch(provider: Provider, lookup: &Lookup<'_>) -> Result<Platform, String> {
    match provider {
        Provider::Vercel => vercel(lookup),
        Provider::Netlify => netlify(lookup),
        Provider::Cloudflare => cloudflare(lookup),
        Provider::Railway => railway(lookup),
        Provider::Fly => fly(lookup),
        Provider::Github => github(lookup),
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn platform(provider: Provider, target: String, lookup: &Lookup<'_>) -> Platform {
    Platform {
        provider,
        target,
        environment: lookup.environment.map(str::to_owned),
        names: BTreeSet::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// Vercel

fn vercel(lookup: &Lookup<'_>) -> Result<Platform, String> {
    let token = lookup.require_token(Provider::Vercel)?;
    let text = lookup
        .read(".vercel/project.json")
        .ok_or("no .vercel/project.json; run `vercel link` first")?;
    let project: Value = serde_json::from_str(&text)
        .map_err(|error| format!(".vercel/project.json is not valid JSON: {error}"))?;
    let id = str_field(&project, "projectId").ok_or(".vercel/project.json has no projectId")?;
    let mut url = format!("{}/v9/projects/{id}/env", lookup.base(Provider::Vercel));
    if let Some(team) = str_field(&project, "orgId").filter(|org| org.starts_with("team_")) {
        url.push_str("?teamId=");
        url.push_str(team);
    }
    let auth = bearer(&token);
    let body = lookup
        .http
        .get_json("Vercel", &url, &[("Authorization", auth.as_str())])?;
    let mut found = platform(Provider::Vercel, id.to_owned(), lookup);
    for entry in body["envs"].as_array().into_iter().flatten() {
        let Some(key) = str_field(entry, "key") else {
            continue;
        };
        let targets: Vec<&str> = match &entry["target"] {
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            Value::String(target) => vec![target.as_str()],
            _ => Vec::new(),
        };
        let wanted = lookup
            .environment
            .is_none_or(|environment| targets.contains(&environment));
        if wanted {
            found.names.insert(key.to_owned());
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// Netlify

fn netlify(lookup: &Lookup<'_>) -> Result<Platform, String> {
    let token = lookup.require_token(Provider::Netlify)?;
    let site = lookup
        .var("NETLIFY_SITE_ID")
        .or_else(|| {
            let text = lookup.read(".netlify/state.json")?;
            let state: Value = serde_json::from_str(&text).ok()?;
            str_field(&state, "siteId").map(str::to_owned)
        })
        .ok_or("no .netlify/state.json; run `netlify link` first or set NETLIFY_SITE_ID")?;
    let base = lookup.base(Provider::Netlify);
    let auth = bearer(&token);
    let headers = [("Authorization", auth.as_str())];
    let url = format!("{base}/api/v1/sites/{site}");
    let details = lookup.http.get_json("Netlify", &url, &headers)?;
    let account = str_field(&details, "account_id")
        .or_else(|| str_field(&details, "account_slug"))
        .ok_or("Netlify did not say which account owns the site")?;
    let url = format!("{base}/api/v1/accounts/{account}/env?site_id={site}");
    let body = lookup.http.get_json("Netlify", &url, &headers)?;
    let mut found = platform(Provider::Netlify, site, lookup);
    for entry in body.as_array().into_iter().flatten() {
        let Some(key) = str_field(entry, "key") else {
            continue;
        };
        let wanted = lookup.environment.is_none_or(|environment| {
            entry["values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|value| str_field(value, "context"))
                .any(|context| context == environment || context == "all")
        });
        if wanted {
            found.names.insert(key.to_owned());
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// Cloudflare

/// The parts of a wrangler config that matter here.
#[derive(Debug, Default, PartialEq, Eq)]
struct Wrangler {
    name: Option<String>,
    account_id: Option<String>,
    pages: bool,
    env_names: Vec<(String, Option<String>)>,
}

fn read_wrangler(lookup: &Lookup<'_>) -> Option<Wrangler> {
    if let Some(text) = lookup.read("wrangler.toml") {
        let table: toml::Table = toml::from_str(&text).ok()?;
        let value = serde_json::to_value(&table).ok()?;
        return Some(wrangler_from(&value));
    }
    for name in ["wrangler.jsonc", "wrangler.json"] {
        if let Some(text) = lookup.read(name) {
            let value: Value = serde_json::from_str(&strip_json_comments(&text)).ok()?;
            return Some(wrangler_from(&value));
        }
    }
    None
}

fn wrangler_from(value: &Value) -> Wrangler {
    let env_names = value["env"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(env, config)| (env.clone(), str_field(config, "name").map(str::to_owned)))
        .collect();
    Wrangler {
        name: str_field(value, "name").map(str::to_owned),
        account_id: str_field(value, "account_id").map(str::to_owned),
        pages: value.get("pages_build_output_dir").is_some(),
        env_names,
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

fn cloudflare(lookup: &Lookup<'_>) -> Result<Platform, String> {
    let token = lookup.require_token(Provider::Cloudflare)?;
    let wrangler = read_wrangler(lookup)
        .ok_or("no wrangler.toml or wrangler.json(c) with the project name")?;
    let name = wrangler
        .name
        .clone()
        .ok_or("the wrangler config has no name")?;
    let account = lookup
        .var("CLOUDFLARE_ACCOUNT_ID")
        .or_else(|| wrangler.account_id.clone())
        .ok_or("set CLOUDFLARE_ACCOUNT_ID or account_id in the wrangler config")?;
    let base = format!(
        "{}/client/v4/accounts/{account}",
        lookup.base(Provider::Cloudflare)
    );
    let auth = bearer(&token);
    let headers = [("Authorization", auth.as_str())];

    if wrangler.pages {
        let url = format!("{base}/pages/projects/{name}");
        let body = cloudflare_result(lookup, &url, &headers)?;
        let environment = lookup.environment.unwrap_or("production");
        let mut found = platform(Provider::Cloudflare, name, lookup);
        found.environment = Some(environment.to_owned());
        let vars = &body["deployment_configs"][environment]["env_vars"];
        found.names.extend(
            vars.as_object()
                .into_iter()
                .flatten()
                .map(|(key, _)| key.clone()),
        );
        return Ok(found);
    }

    let script = match lookup.environment {
        Some(environment) => wrangler
            .env_names
            .iter()
            .find(|(env, _)| env == environment)
            .and_then(|(_, name)| name.clone())
            .unwrap_or_else(|| format!("{name}-{environment}")),
        None => name,
    };
    let url = format!("{base}/workers/scripts/{script}/settings");
    let body = cloudflare_result(lookup, &url, &headers)?;
    let mut found = platform(Provider::Cloudflare, script, lookup);
    let bindings = body["bindings"].as_array().into_iter().flatten();
    for binding in bindings {
        let kind = str_field(binding, "type").unwrap_or_default();
        if matches!(kind, "plain_text" | "secret_text" | "json") {
            if let Some(name) = str_field(binding, "name") {
                found.names.insert(name.to_owned());
            }
        }
    }
    Ok(found)
}

/// The `result` of a Cloudflare API response, or its first error message.
fn cloudflare_result(
    lookup: &Lookup<'_>,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<Value, String> {
    let mut body = lookup.http.get_json("Cloudflare", url, headers)?;
    if body["success"].as_bool() == Some(false) {
        let message = body["errors"][0]["message"]
            .as_str()
            .unwrap_or("unknown error");
        return Err(format!("Cloudflare: {message}"));
    }
    Ok(body.get_mut("result").map_or(Value::Null, Value::take))
}

// ---------------------------------------------------------------------------------------------
// Railway

const RAILWAY_TOKEN_QUERY: &str = "query { projectToken { projectId environmentId } }";
const RAILWAY_ENVIRONMENTS_QUERY: &str = "query envs($id: String!) { project(id: $id) { \
                                          environments { edges { node { id name } } } } }";
const RAILWAY_VARIABLES_QUERY: &str = "query vars($projectId: String!, $environmentId: String!, \
                                       $serviceId: String) { variables(projectId: $projectId, \
                                       environmentId: $environmentId, serviceId: $serviceId) }";

fn railway_query(
    lookup: &Lookup<'_>,
    token: &str,
    query: &str,
    variables: &Value,
) -> Result<Value, String> {
    let url = format!("{}/graphql/v2", lookup.base(Provider::Railway));
    let body = json!({ "query": query, "variables": variables }).to_string();
    let headers = [("Project-Access-Token", token)];
    let mut reply = lookup.http.post_json("Railway", &url, &headers, &body)?;
    if let Some(message) = reply["errors"][0]["message"].as_str() {
        return Err(format!("Railway: {message}"));
    }
    Ok(reply.get_mut("data").map_or(Value::Null, Value::take))
}

fn railway(lookup: &Lookup<'_>) -> Result<Platform, String> {
    let token = lookup.require_token(Provider::Railway)?;
    let ids = railway_query(lookup, &token, RAILWAY_TOKEN_QUERY, &json!({}))?;
    let project = str_field(&ids["projectToken"], "projectId")
        .ok_or("RAILWAY_TOKEN is not a project token")?
        .to_owned();
    let mut environment = str_field(&ids["projectToken"], "environmentId")
        .ok_or("RAILWAY_TOKEN is not a project token")?
        .to_owned();
    if let Some(wanted) = lookup.environment {
        let data = railway_query(
            lookup,
            &token,
            RAILWAY_ENVIRONMENTS_QUERY,
            &json!({ "id": project }),
        )?;
        let edges = data["project"]["environments"]["edges"].as_array();
        edges
            .into_iter()
            .flatten()
            .map(|edge| &edge["node"])
            .find(|node| str_field(node, "name") == Some(wanted))
            .and_then(|node| str_field(node, "id"))
            .ok_or_else(|| format!("Railway has no `{wanted}` environment in this project"))?
            .clone_into(&mut environment);
    }
    let variables = json!({
        "projectId": project,
        "environmentId": environment,
        "serviceId": lookup.var("RAILWAY_SERVICE_ID"),
    });
    let data = railway_query(lookup, &token, RAILWAY_VARIABLES_QUERY, &variables)?;
    let mut found = platform(Provider::Railway, project, lookup);
    // The API returns values too; keep the names and drop the rest right away.
    if let Value::Object(map) = &data["variables"] {
        found.names.extend(map.keys().cloned());
    }
    drop(data);
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// Fly.io

fn fly(lookup: &Lookup<'_>) -> Result<Platform, String> {
    let token = lookup.require_token(Provider::Fly)?;
    let config: Option<toml::Table> = lookup
        .read("fly.toml")
        .and_then(|text| toml::from_str(&text).ok());
    let app = lookup
        .var("FLY_APP")
        .or_else(|| {
            config
                .as_ref()
                .and_then(|config| config.get("app"))
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .ok_or("no app in fly.toml; set FLY_APP or run `fly launch`")?;
    let auth = if token.starts_with("FlyV1 ") {
        token
    } else {
        bearer(&token)
    };
    let url = format!("{}/v1/apps/{app}/secrets", lookup.base(Provider::Fly));
    let body = lookup
        .http
        .get_json("Fly.io", &url, &[("Authorization", auth.as_str())])?;
    let list = body
        .as_array()
        .or_else(|| body["secrets"].as_array())
        .into_iter()
        .flatten();
    let mut found = platform(Provider::Fly, app, lookup);
    for secret in list {
        if let Some(name) = str_field(secret, "name").or_else(|| str_field(secret, "label")) {
            found.names.insert(name.to_owned());
        }
    }
    // `[env]` in fly.toml is deployed with the app as plain variables.
    let env_table = config
        .as_ref()
        .and_then(|config| config.get("env"))
        .and_then(toml::Value::as_table);
    if let Some(table) = env_table {
        found.names.extend(table.keys().cloned());
    }
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// GitHub

/// `owner/repo` from `GITHUB_REPOSITORY` or the `origin` remote.
pub fn github_repository(root: &Path, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(repository) = env("GITHUB_REPOSITORY").filter(|repo| repo.contains('/')) {
        return Some(repository.trim().to_owned());
    }
    let output = Command::new("git")
        .arg("-C")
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

fn github(lookup: &Lookup<'_>) -> Result<Platform, String> {
    let token = lookup.require_token(Provider::Github)?;
    let repository = github_repository(lookup.root, lookup.env)
        .ok_or("set GITHUB_REPOSITORY=owner/repo or add a GitHub `origin` remote")?;
    let base = lookup.base(Provider::Github);
    let prefix = match lookup.environment {
        Some(environment) => format!("{base}/repos/{repository}/environments/{environment}"),
        None => format!("{base}/repos/{repository}/actions"),
    };
    let auth = bearer(&token);
    let headers = [
        ("Authorization", auth.as_str()),
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let mut found = platform(Provider::Github, repository, lookup);
    for (kind, field) in [("secrets", "secrets"), ("variables", "variables")] {
        for page in 1..=10 {
            let url = format!("{prefix}/{kind}?per_page=100&page={page}");
            let body = lookup.http.get_json("GitHub", &url, &headers)?;
            let items = body[field].as_array().map_or(&[][..], Vec::as_slice);
            found.names.extend(
                items
                    .iter()
                    .filter_map(|item| str_field(item, "name"))
                    .map(str::to_owned),
            );
            if items.len() < 100 {
                break;
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn reads_wrangler_configs() {
        let value = json!({
            "name": "shop",
            "account_id": "abc",
            "pages_build_output_dir": "dist",
            "env": { "staging": { "name": "shop-stage" } }
        });
        let wrangler = wrangler_from(&value);
        assert_eq!(wrangler.name.as_deref(), Some("shop"));
        assert_eq!(wrangler.account_id.as_deref(), Some("abc"));
        assert!(wrangler.pages);
        assert_eq!(
            wrangler.env_names,
            [("staging".to_owned(), Some("shop-stage".to_owned()))]
        );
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
