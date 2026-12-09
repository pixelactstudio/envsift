//! `envsift drift` against mocked platform APIs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

use mockito::{Matcher, Server};
use opsb_common::{Project, fake_token, output, stdout};
use serde_json::{Value, json};

const EXAMPLE: &str = "DATABASE_URL=\nSTRIPE_KEY=\n# @optional\nLOG_LEVEL=\n";

fn project() -> Project {
    let project = Project::empty();
    project.write(".env.example", EXAMPLE);
    project.write(
        "src/server.js",
        "const db = process.env.DATABASE_URL;\nconst stripe = process.env.STRIPE_KEY;\n",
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
        .mock("GET", "/v9/projects/prj_shop/env")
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
    let vercel = &report["providers"][0];
    assert_eq!(vercel["provider"], json!("vercel"));
    assert_eq!(vercel["target"], json!("prj_shop"));
    assert_eq!(vercel["missing"], json!(["STRIPE_KEY"]));
    assert_eq!(vercel["extra"], json!(["OLD_FEATURE_FLAG"]));
    assert!(!out.contains(&token));
}

#[test]
fn passes_when_netlify_matches() {
    let project = project();
    project.write(".netlify/state.json", r#"{ "siteId": "site-1" }"#);
    let mut server = Server::new();
    let site = server
        .mock("GET", "/api/v1/sites/site-1")
        .with_status(200)
        .with_body(r#"{ "account_id": "acct-1" }"#)
        .create();
    let env = server
        .mock("GET", "/api/v1/accounts/acct-1/env")
        .match_query(Matcher::UrlEncoded("site_id".into(), "site-1".into()))
        .with_status(200)
        .with_body(
            json!([
                { "key": "DATABASE_URL", "values": [{ "context": "all" }] },
                { "key": "STRIPE_KEY", "values": [{ "context": "production" }] },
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
    assert!(out.contains("netlify"), "{out}");
    assert!(out.contains("site-1"), "{out}");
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
}

#[test]
fn explains_api_errors() {
    let project = project();
    project.write(".vercel/project.json", r#"{ "projectId": "prj_shop" }"#);
    let mut server = Server::new();
    let _mock = server
        .mock("GET", "/v9/projects/prj_shop/env")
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
fn needs_a_token() {
    let project = project();
    let out = output(project.envsift().arg("drift"), 2);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("VERCEL_TOKEN"), "{stderr}");
}
