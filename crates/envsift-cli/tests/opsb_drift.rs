//! `envsift drift` against mocked platform APIs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

use std::fs;

use mockito::{Matcher, Server};
use opsb_common::{Project, fake_token, output, stdout};
use serde_json::{Value, json};

const EXAMPLE: &str = "DATABASE_URL=\nSTRIPE_KEY=\n# @optional\nLOG_LEVEL=\n";

fn project() -> Project {
    let project = Project::empty();
    project.write(".env.example", EXAMPLE);
    project.write(
        "src/server.js",
        "const db = process.env.DATABASE_URL;\nconst stripe = process.env.STRIPE_KEY;\n\
         const level = process.env.LOG_LEVEL;\n",
    );
    project
}

#[test]
fn reports_missing_and_extra_names_on_vercel() {
    let project = project();
    project.write(
        ".vercel/project.json",
        r#"{ "projectId": "prj_shop", "orgId": "team_shop" }"#,
    );
    let token = fake_token("vercel_");
    let mut server = Server::new();
    let mock = server
        .mock("GET", "/v10/projects/prj_shop/env")
        .match_query(Matcher::UrlEncoded("teamId".into(), "team_shop".into()))
        .match_header("authorization", format!("Bearer {token}").as_str())
        .with_status(200)
        .with_body(
            json!({
                "envs": [
                    { "key": "DATABASE_URL", "target": ["production", "preview"] },
                    { "key": "OLD_FEATURE_FLAG", "target": ["production"] },
                ]
            })
            .to_string(),
        )
        .create();

    let out = stdout(
        project
            .envsift()
            .args(["drift", "--vercel", "--json"])
            .env("VERCEL_TOKEN", &token)
            .env("ENVSIFT_VERCEL_API", server.url()),
        1,
    );
    mock.assert();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["drift"], json!(true));
    let [production, preview] = report["providers"].as_array().unwrap().as_slice() else {
        panic!("{out}");
    };
    assert_eq!(production["provider"], json!("vercel"));
    assert_eq!(production["target"], json!("prj_shop"));
    assert_eq!(production["app"], json!("."));
    assert_eq!(production["foundIn"], json!(".vercel/project.json"));
    assert_eq!(production["environment"], json!("production"));
    assert_eq!(production["missing"], json!(["STRIPE_KEY"]));
    assert_eq!(production["neededToStart"], json!([]));
    assert_eq!(production["namedInCode"], json!([]));
    assert_eq!(production["optional"], json!(["LOG_LEVEL"]));
    assert_eq!(production["extra"], json!(["OLD_FEATURE_FLAG"]));
    let command = "vercel env add STRIPE_KEY";
    assert_eq!(production["commands"], json!([command]));
    assert_eq!(preview["environment"], json!("preview"));
    assert_eq!(preview["missing"], json!(["STRIPE_KEY"]));
    assert_eq!(preview["extra"], json!([]));
    // The mock has no shared variables of the team.
    let note = "The shared variables of the Vercel team could not be read, so a name from there \
                can be listed as missing";
    assert_eq!(report["notes"], json!([note]));
    assert!(!out.contains(&token));
}

#[test]
fn compares_the_apps_of_a_repository_with_their_projects() {
    let project = Project::empty();
    let root = r#"{ "private": true, "workspaces": ["apps/*"] }"#;
    project.write("package.json", root);
    for (app, name) in [("web", "WEB_URL"), ("api", "API_KEY")] {
        let package = format!(r#"{{ "name": "{app}", "scripts": {{ "start": "node ." }} }}"#);
        project.write(&format!("apps/{app}/package.json"), &package);
        let code = format!("use(process.env.{name}, process.env.BOTH);\n");
        project.write(&format!("apps/{app}/index.js"), &code);
        project.write(&format!("apps/{app}/vercel.json"), "{}");
    }
    project.write(".env.example", "WEB_URL=\nAPI_KEY=\nBOTH=\n");
    project.write("apps/api/fly.toml", "app = \"shop-api\"\n");
    let repo = json!({
        "remoteName": "origin",
        "projects": [
            { "id": "prj_web", "name": "shop-web", "directory": "apps/web", "orgId": "user_1" },
        ],
    });
    project.write(".vercel/repo.json", &repo.to_string());
    let mut server = Server::new();
    let names = json!([
        { "key": "BOTH", "target": ["production", "preview", "development"] },
        { "key": "API_KEY", "target": ["production"] },
        { "key": "ONLY_LOCAL", "target": ["development"] },
    ]);
    let mock = server
        .mock("GET", "/v10/projects/prj_web/env")
        .with_body(json!({ "envs": names }).to_string())
        .expect(3)
        .create();
    let drift = |args: &[&str], code| {
        let mut command = project.envsift();
        command
            .arg("drift")
            .args(args)
            .env("VERCEL_TOKEN", fake_token("vercel_"))
            .env("ENVSIFT_VERCEL_API", server.url());
        stdout(&mut command, code)
    };

    let report: Value = serde_json::from_str(&drift(&["--json"], 1)).unwrap();
    let web = &report["providers"][0];
    assert_eq!(web["app"], json!("apps/web"));
    assert_eq!(web["target"], json!("shop-web"));
    // Only what `apps/web` reads. `API_KEY` is of no use there, but the repository has it.
    assert_eq!(web["missing"], json!(["WEB_URL"]));
    assert_eq!(web["extra"], json!([]));
    let command = "vercel env add WEB_URL --cwd apps/web";
    assert_eq!(web["commands"], json!([command]));
    let skipped = report["notChecked"].as_array().unwrap().iter();
    let skipped: Vec<String> = skipped
        .map(|it| {
            let text = |field: &str| it[field].as_str().unwrap().to_owned();
            [text("app"), text("provider"), text("reason")].join(" ")
        })
        .collect();
    assert_eq!(skipped[0], "apps/api vercel run `vercel link`");
    let fly = "apps/api fly set FLY_API_TOKEN";
    assert!(skipped[1].starts_with(fly), "{skipped:?}");

    // Development is only what people download, so it counts when they ask for it.
    let args = ["--app", "web", "--env", "development", "--json"];
    let report: Value = serde_json::from_str(&drift(&args, 1)).unwrap();
    let providers = report["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["environment"], json!("development"));
    assert_eq!(providers[0]["extra"], json!(["ONLY_LOCAL"]));

    let text = drift(&["--app", "web"], 1);
    let title = "apps/web on Vercel  shop-web · .vercel/repo.json";
    assert!(text.contains(title), "{text}");
    let row = text.lines().find(|line| line.contains("WEB_URL")).unwrap();
    assert_eq!(row.matches("✗ missing").count(), 2, "{text}");
    assert!(text.contains(&format!("→ {command}")), "{text}");
    mock.assert();
}

/// envsift does not read Dart, so only the example file says what the app needs.
#[test]
fn an_app_in_another_language_is_compared_with_its_example_file() {
    let project = Project::empty();
    let example = "DATABASE_URL=\nAPI_KEY=\n# optional\nREGION=\n";
    project.write(".env.example", example);
    let code = "final key = Platform.environment['API_KEY'];\n";
    project.write("bin/server.dart", code);
    project.write(".vercel/project.json", r#"{ "projectId": "prj_shop" }"#);
    let mut server = Server::new();
    let envs = json!([{ "key": "DATABASE_URL", "target": ["production"] }]);
    let _mock = server
        .mock("GET", "/v10/projects/prj_shop/env")
        .match_query(Matcher::Any)
        .with_body(json!({ "envs": envs }).to_string())
        .create();
    let drift = |args: &[&str]| {
        let mut command = project.envsift();
        command
            .arg("drift")
            .args(args)
            .env("VERCEL_TOKEN", fake_token("vercel_"))
            .env("ENVSIFT_VERCEL_API", server.url());
        stdout(&mut command, 1)
    };
    let report: Value = serde_json::from_str(&drift(&["--json"])).unwrap();
    assert_eq!(report["providers"][0]["missing"], json!(["API_KEY"]));
    assert_eq!(report["providers"][0]["optional"], json!(["REGION"]));
    let note = "No code that reads variables was found, so the names come from the example file";
    let notes = report["notes"].as_array().unwrap();
    assert!(notes.contains(&json!(note)), "{notes:?}");
    assert!(drift(&[]).contains(note));

    // Without the file nobody knows.
    fs::remove_file(project.root.join(".env.example")).unwrap();
    let note = "No code that reads variables was found, so nothing is known to be missing";
    let text = drift(&[]);
    assert!(text.contains(note), "{text}");
}

#[test]
fn a_name_that_the_code_only_names_is_missing_too() {
    let project = Project::empty();
    project.write(".env.example", "PORT=\nJWT_SECRET=\nAPI_URL=\nTEST_KEY=\n");
    let code = "const Env = { read: (key, other) => process.env[key] ?? other };\n\
                sign(Env.read('JWT_SECRET'), Env.read('API_URL', 'http://localhost'));\n\
                listen(process.env.PORT);\n";
    project.write("src/server.js", code);
    project.write("src/server.test.js", "Env.read('TEST_KEY');\n");
    project.write(".vercel/project.json", r#"{ "projectId": "prj_shop" }"#);
    let mut server = Server::new();
    let envs = json!([{ "key": "PORT", "target": ["production"] }]);
    let _mock = server
        .mock("GET", "/v10/projects/prj_shop/env")
        .match_query(Matcher::Any)
        .with_body(json!({ "envs": envs }).to_string())
        .create();
    let drift = |args: &[&str]| {
        let mut command = project.envsift();
        command
            .arg("drift")
            .args(args)
            .env("VERCEL_TOKEN", fake_token("vercel_"))
            .env("ENVSIFT_VERCEL_API", server.url());
        // Nobody knows how the name is read, and CI should still stop.
        stdout(&mut command, 1)
    };
    let report: Value = serde_json::from_str(&drift(&["--json"])).unwrap();
    let production = &report["providers"][0];
    assert_eq!(production["missing"], json!(["JWT_SECRET"]));
    assert_eq!(production["namedInCode"], json!(["JWT_SECRET"]));
    assert_eq!(production["neededToStart"], json!([]));
    assert_eq!(production["optional"], json!(["API_URL"]));
    let text = drift(&[]);
    let line = "Named in the code, not read in a way EnvSift knows: JWT_SECRET";
    assert!(text.contains(line), "{text}");
}

#[test]
fn an_unknown_environment_is_an_error() {
    let project = project();
    project.write(".vercel/project.json", r#"{ "projectId": "prj_shop" }"#);
    let own = |status: usize, body: &str| {
        let mut server = Server::new();
        let _names = server
            .mock("GET", "/v10/projects/prj_shop/env")
            .with_body(r#"{ "envs": [] }"#)
            .create();
        let path = "/v9/projects/prj_shop/custom-environments";
        let mock = server.mock("GET", path).with_status(status);
        let _environments = mock.with_body(body).create();
        let mut command = project.envsift();
        command
            .args(["drift", "--env", "prod"])
            .env("VERCEL_TOKEN", fake_token("vercel_"))
            .env("ENVSIFT_VERCEL_API", server.url());
        let out = output(&mut command, 3);
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    for (status, body) in [(200, r#"{ "environments": [] }"#), (404, "{}")] {
        let stderr = own(status, body);
        assert!(stderr.contains("no environment `prod`"), "{stderr}");
    }
    // Nobody knows whether it is there.
    let stderr = own(500, "{}");
    assert!(stderr.contains("HTTP 500"), "{stderr}");
}

#[test]
fn reads_every_page_of_vercel() {
    let project = project();
    project.write(".vercel/project.json", r#"{ "projectId": "prj_shop" }"#);
    let mut server = Server::new();
    let path = "/v10/projects/prj_shop/env";
    let page = |name: &str, next: Value| {
        let entry = json!({ "key": name, "target": ["production"] });
        json!({ "envs": [entry], "pagination": { "next": next } }).to_string()
    };
    let _first = server
        .mock("GET", path)
        .with_body(page("DATABASE_URL", json!(5)))
        .create();
    let _last = server
        .mock("GET", format!("{path}?until=5").as_str())
        .with_body(page("STRIPE_KEY", Value::Null))
        .create();
    let mut command = project.envsift();
    command
        .args(["drift", "--json"])
        .env("VERCEL_TOKEN", fake_token("vercel_"))
        .env("ENVSIFT_VERCEL_API", server.url());
    let report: Value = serde_json::from_str(&stdout(&mut command, 0)).unwrap();
    assert_eq!(report["providers"][0]["names"], json!(2));
}

#[test]
fn a_worker_without_an_answer_is_an_error() {
    let project = project();
    let config = "name = \"shop\"\naccount_id = \"acct\"\n[env.staging]\n[env.preview]\n";
    project.write("wrangler.toml", config);
    let binding = |name: &str| json!({ "type": "secret_text", "name": name });
    let bindings = [binding("DATABASE_URL"), binding("STRIPE_KEY")];
    let body = json!({ "success": true, "result": { "bindings": bindings } }).to_string();
    let mut server = Server::new();
    let mocks = [("shop", 200), ("shop-staging", 500), ("shop-preview", 404)];
    let _mocks = mocks.map(|(worker, status)| {
        let path = format!("/client/v4/accounts/acct/workers/scripts/{worker}/settings");
        let mock = server.mock("GET", path.as_str()).with_status(status);
        mock.with_body(&body).create()
    });
    let mut command = project.envsift();
    command
        .args(["drift", "--json"])
        .env("CLOUDFLARE_API_TOKEN", fake_token("cf_"))
        .env("ENVSIFT_CLOUDFLARE_API", server.url());
    let report: Value = serde_json::from_str(&stdout(&mut command, 3)).unwrap();
    assert_eq!(report["providers"].as_array().unwrap().len(), 1);
    assert_eq!(report["drift"], json!(false));
    let error = "the Worker shop-staging: Cloudflare answered with HTTP 500";
    assert_eq!(report["errors"][0]["reason"], json!(error));
    assert_eq!(report["errors"].as_array().unwrap().len(), 1);
    let note = "The Worker shop-preview is not deployed yet";
    assert_eq!(report["notes"], json!([note]));
}

#[test]
fn one_platform_that_fails_does_not_hide_the_others() {
    let project = project();
    project.write("fly.toml", "app = \"shop\"\n\n[env]\nSTRIPE_KEY = \"x\"\n");
    project.write(".netlify/state.json", r#"{ "siteId": "site-1" }"#);
    let mut server = Server::new();
    let _fly = server
        .mock("GET", "/v1/apps/shop/secrets")
        .with_body(r#"{ "secrets": [{ "name": "DATABASE_URL", "digest": "1" }] }"#)
        .create();
    let _netlify = server
        .mock("GET", "/api/v1/sites/site-1")
        .with_status(401)
        .create();
    let mut command = project.envsift();
    command
        .args(["drift", "--json"])
        .env("FLY_API_TOKEN", fake_token("fly_"))
        .env("ENVSIFT_FLY_API", server.url())
        .env("NETLIFY_AUTH_TOKEN", fake_token("netlify_"))
        .env("ENVSIFT_NETLIFY_API", server.url());
    let report: Value = serde_json::from_str(&stdout(&mut command, 3)).unwrap();
    assert_eq!(report["drift"], json!(false));
    assert_eq!(report["providers"][0]["provider"], json!("fly"));
    assert_eq!(report["errors"][0]["provider"], json!("netlify"));
    let reason = report["errors"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("HTTP 401"), "{reason}");
}

#[test]
fn passes_when_netlify_matches() {
    let project = project();
    project.write(".netlify/state.json", r#"{ "siteId": "site-1" }"#);
    let mut server = Server::new();
    let site = server
        .mock("GET", "/api/v1/sites/site-1")
        .with_status(200)
        .with_body(r#"{ "account_id": "acct-1", "name": "shop" }"#)
        .create();
    let env = server
        .mock("GET", "/api/v1/accounts/acct-1/env")
        .match_query(Matcher::UrlEncoded("site_id".into(), "site-1".into()))
        .with_status(200)
        .with_body(
            json!([
                { "key": "DATABASE_URL", "values": [{ "context": "all" }] },
                { "key": "STRIPE_KEY", "values": [
                    { "context": "production" },
                    { "context": "deploy-preview" },
                    { "context": "branch-deploy" },
                ] },
            ])
            .to_string(),
        )
        .create();

    let out = stdout(
        project
            .envsift()
            .arg("drift")
            .env("NETLIFY_AUTH_TOKEN", fake_token("netlify_"))
            .env("ENVSIFT_NETLIFY_API", server.url()),
        0,
    );
    site.assert();
    env.assert();
    assert!(out.contains("Netlify  shop · .netlify/state.json"), "{out}");
    assert!(out.contains("Nothing is missing"), "{out}");
    assert!(out.contains("Every platform matches the project"), "{out}");
}

#[test]
fn compares_a_cloudflare_pages_project() {
    let project = project();
    let config = "name = \"shop\"\naccount_id = \"acct\"\npages_build_output_dir = \"dist\"\n";
    project.write("wrangler.toml", config);
    let live = json!({ "production": { "env_vars": { "DATABASE_URL": {} } } });
    let body = json!({ "success": true, "result": { "deployment_configs": live } });
    let mut server = Server::new();
    let _mock = server
        .mock("GET", "/client/v4/accounts/acct/pages/projects/shop")
        .with_body(body.to_string())
        .create();
    let mut command = project.envsift();
    command
        .args(["drift", "--json"])
        .env("CLOUDFLARE_API_TOKEN", fake_token("cf_"))
        .env("ENVSIFT_CLOUDFLARE_API", server.url());
    let report: Value = serde_json::from_str(&stdout(&mut command, 1)).unwrap();
    let live = &report["providers"][0];
    assert_eq!(live["missing"], json!(["STRIPE_KEY"]));
    let add = "wrangler pages secret put STRIPE_KEY --project-name shop --env production";
    assert_eq!(live["commands"], json!([add]));
}

#[test]
fn compares_github_secrets_with_workflows() {
    let project = project();
    project.write(
        ".github/workflows/deploy.yml",
        "on: push\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    steps:\n      \
         - run: ./deploy.sh\n        env:\n          KEY: ${{ secrets.DEPLOY_KEY }}\n          \
         REGION: ${{ vars.DEPLOY_REGION }}\n          TOKEN: ${{ secrets.GITHUB_TOKEN }}\n",
    );
    let mut server = Server::new();
    let page = Matcher::AllOf(vec![
        Matcher::UrlEncoded("per_page".into(), "100".into()),
        Matcher::UrlEncoded("page".into(), "1".into()),
    ]);
    let secrets = server
        .mock("GET", "/repos/acme/shop/actions/secrets")
        .match_query(page.clone())
        .with_status(200)
        .with_body(r#"{ "total_count": 2, "secrets": [{ "name": "DEPLOY_KEY" }, { "name": "UNUSED_KEY" }] }"#)
        .create();
    let variables = server
        .mock("GET", "/repos/acme/shop/actions/variables")
        .match_query(page)
        .with_status(200)
        .with_body(r#"{ "total_count": 0, "variables": [] }"#)
        .create();

    let out = stdout(
        project
            .envsift()
            .args(["drift", "--github", "--json"])
            .env("GITHUB_TOKEN", fake_token("gh_test_"))
            .env("GITHUB_REPOSITORY", "acme/shop")
            .env("ENVSIFT_GITHUB_API", server.url()),
        1,
    );
    secrets.assert();
    variables.assert();
    let report: Value = serde_json::from_str(&out).unwrap();
    let github = &report["providers"][0];
    assert_eq!(github["missing"], json!(["DEPLOY_REGION"]));
    assert_eq!(github["extra"], json!(["UNUSED_KEY"]));
    assert_eq!(github["commands"], json!(["gh variable set DEPLOY_REGION"]));
}

#[cfg(unix)]
#[test]
fn starts_no_program_that_the_git_config_names() {
    let project = project();
    project.write(
        ".github/workflows/deploy.yml",
        "on: push\njobs:\n  deploy:\n    env:\n      KEY: ${{ secrets.DEPLOY_KEY }}\n",
    );
    project.init_git();
    let remote = "https://github.com/acme/shop.git";
    project.git(&["remote", "add", "origin", remote]);
    project.name_programs();
    // A changed file makes git look closer.
    project.write("src/server.js", "listen(process.env.DATABASE_URL);\n");
    let mut server = Server::new();
    let secrets = json!({ "total_count": 1, "secrets": [{ "name": "DEPLOY_KEY" }] });
    let variables = json!({ "total_count": 0, "variables": [] });
    let _mocks = [("secrets", secrets), ("variables", variables)].map(|(kind, body)| {
        let path = format!("/repos/acme/shop/actions/{kind}");
        let mock = server.mock("GET", path.as_str());
        let mock = mock.match_query(Matcher::Any);
        mock.with_body(body.to_string()).create()
    });
    let mut command = project.envsift();
    command
        .args(["drift", "--github", "--json"])
        .env("GITHUB_TOKEN", fake_token("gh_test_"))
        .env("ENVSIFT_GITHUB_API", server.url());
    let report: Value = serde_json::from_str(&stdout(&mut command, 0)).unwrap();
    // The name of the repository comes from git.
    assert_eq!(report["providers"][0]["target"], json!("acme/shop"));
    assert_eq!(project.started(), [""; 0]);
    // git alone does start them.
    project.git(&["add", "src"]);
    assert!(project.started().contains(&"monitor"));
}

#[test]
fn explains_api_errors() {
    let project = project();
    project.write(".vercel/project.json", r#"{ "projectId": "prj_shop" }"#);
    let mut server = Server::new();
    let _mock = server
        .mock("GET", "/v10/projects/prj_shop/env")
        .with_status(403)
        .with_body(r#"{ "error": { "message": "forbidden" } }"#)
        .create();
    let out = output(
        project
            .envsift()
            .args(["drift", "--vercel"])
            .env("VERCEL_TOKEN", fake_token("vercel_"))
            .env("ENVSIFT_VERCEL_API", server.url()),
        3,
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.to_lowercase().contains("vercel"), "{stderr}");
}

#[test]
fn says_which_platforms_it_found_without_a_token() {
    let project = project();
    let error = |project: &Project| -> Value {
        let out = stdout(project.envsift().args(["drift", "--json"]), 2);
        serde_json::from_str::<Value>(&out).unwrap()["error"].take()
    };
    let nothing = error(&project);
    assert_eq!(nothing["message"], "nothing here says where it is deployed");
    assert!(nothing["next"].as_str().unwrap().contains("VERCEL_TOKEN"));

    project.write("fly.toml", "app = \"shop\"\n");
    project.write("netlify.toml", "");
    let found = error(&project);
    assert_eq!(found["message"], "no platform could be asked");
    let why = "found Netlify (netlify.toml), Fly.io (fly.toml)";
    assert_eq!(found["why"], why);
    let next = found["next"].as_str().unwrap();
    for step in [
        "run `netlify link`",
        "set NETLIFY_AUTH_TOKEN (from https://",
        "set FLY_API_TOKEN",
    ] {
        assert!(next.contains(step), "{next}");
    }
}

#[test]
fn fly_flag_without_fly_toml_exits_2() {
    let project = Project::empty();
    let out = output(project.envsift().args(["drift", "--fly", "--json"]), 2);
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("fly.toml"),
        "{error}"
    );
}
