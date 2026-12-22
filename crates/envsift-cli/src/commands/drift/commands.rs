//! The command that adds a variable on a platform.

use envsift_core::quote::quote_name;

use super::links::Link;
use super::providers::{Provider, Target};

/// Where a variable has to be added.
pub struct Place<'a> {
    /// The app on the platform.
    pub link: &'a Link<'a>,
    /// The project there.
    pub target: &'a Target,
    /// Service of a Railway project.
    pub service: Option<&'a str>,
    /// The environment, or `None` for all of them.
    pub environment: Option<&'a str>,
    /// Whether it is a GitHub variable and not a secret.
    pub is_variable: bool,
    /// The folder the user is in, relative to the root.
    pub here: &'a str,
}

impl Place<'_> {
    /// The command that adds `name`. It asks for the value, or has `<value>` where it goes. `None`
    /// when a name cannot be written in a shell.
    pub fn add(&self, name: &str) -> Option<String> {
        let name = quote_name(name)?;
        let folder = way(self.here, &self.link.dir);
        let mut command = match self.link.provider {
            // Asks for the environments too. Older versions have no option for them.
            Provider::Vercel => format!("vercel env add {name}"),
            Provider::Netlify => format!("netlify env:set {name} <value>"),
            Provider::Cloudflare if self.target.is_pages => {
                format!("wrangler pages secret put {name}")
            }
            Provider::Cloudflare => format!("wrangler secret put {name}"),
            Provider::Railway => format!("railway variable set {name}=<value>"),
            Provider::Fly => format!("fly secrets set {name}=<value>"),
            Provider::Github if self.is_variable => format!("gh variable set {name}"),
            Provider::Github => format!("gh secret set {name}"),
        };
        let mut add = |option: &str, value: Option<&str>| {
            if let Some(value) = value {
                command.push_str(option);
                command.push_str(&quote_name(value)?);
            }
            Some(())
        };
        let id = Some(self.target.id.as_str());
        let folder = Some(folder.as_str()).filter(|folder| !folder.is_empty());
        match self.link.provider {
            Provider::Vercel => add(" --cwd ", folder)?,
            Provider::Netlify => {
                add(" --context ", self.environment)?;
                add(" --site ", id.filter(|_| folder.is_some()))?;
            }
            Provider::Cloudflare if self.target.is_pages => {
                add(" --project-name ", id)?;
                add(" --env ", self.environment)?;
            }
            Provider::Cloudflare => {
                add(" --env ", self.environment)?;
                add(" --cwd ", folder)?;
            }
            Provider::Railway => {
                add(" --service ", self.service)?;
                add(" --environment ", self.environment)?;
            }
            Provider::Fly => add(" --app ", id)?,
            Provider::Github => add(" --env ", self.environment)?,
        }
        Some(command)
    }
}

/// How to get from one folder to another. Both are relative to the root, `""` is the root.
fn way(from: &str, to: &str) -> String {
    let parts = |path: &str| -> Vec<String> {
        let parts = path.split('/').filter(|part| !part.is_empty());
        parts.map(str::to_owned).collect()
    };
    let (from, to) = (parts(from), parts(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut way = vec!["..".to_owned(); from.len() - common];
    way.extend_from_slice(&to[common..]);
    way.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_command_of_each_platform() {
        let shown = |provider, is_pages, environment| {
            let target = Target {
                is_pages,
                ..Target::new("shop".to_owned())
            };
            let link = Link {
                provider,
                app: None,
                dir: "apps/web".to_owned(),
                found_in: String::new(),
                target: Ok(target.clone()),
            };
            let place = Place {
                link: &link,
                target: &target,
                service: Some("web").filter(|_| provider == Provider::Railway),
                environment,
                is_variable: false,
                here: "",
            };
            place.add("API_KEY").unwrap()
        };
        let live = Some("production");
        let cases = [
            (
                shown(Provider::Vercel, false, live),
                "vercel env add API_KEY --cwd apps/web",
            ),
            (
                shown(Provider::Netlify, false, live),
                "netlify env:set API_KEY <value> --context production --site shop",
            ),
            (
                shown(Provider::Cloudflare, false, None),
                "wrangler secret put API_KEY --cwd apps/web",
            ),
            (
                shown(Provider::Cloudflare, true, Some("preview")),
                "wrangler pages secret put API_KEY --project-name shop --env preview",
            ),
            (
                shown(Provider::Railway, false, live),
                "railway variable set API_KEY=<value> --service web --environment production",
            ),
            (
                shown(Provider::Fly, false, None),
                "fly secrets set API_KEY=<value> --app shop",
            ),
            (
                shown(Provider::Github, false, live),
                "gh secret set API_KEY --env production",
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(command, expected);
        }
    }

    #[test]
    fn names_of_a_repository_are_quoted() {
        let target = Target::new("a; rm".to_owned());
        let link = Link {
            provider: Provider::Fly,
            app: None,
            dir: String::new(),
            found_in: "fly.toml".to_owned(),
            target: Ok(target.clone()),
        };
        let place = Place {
            link: &link,
            target: &target,
            service: None,
            environment: None,
            is_variable: false,
            here: "",
        };
        let command = place.add("A").unwrap();
        assert!(!command.ends_with("--app a; rm"), "{command}");
        assert_eq!(place.add("A\nB"), None);
    }

    #[test]
    fn finds_the_way_between_folders() {
        assert_eq!(way("", "apps/web"), "apps/web");
        assert_eq!(way("apps/web", "apps/web"), "");
        assert_eq!(way("apps/web/src", "apps/api"), "../../api");
        assert_eq!(way("apps", ""), "..");
    }
}
