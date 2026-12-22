//! `envsift fix`: what it plans, what it changes and what it leaves to a person.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

use std::fs;
use std::path::PathBuf;

use envsift_cli::commands::Context;
use envsift_cli::commands::fix::{Filter, Fix, FixKind, apply, plan};
use envsift_cli::commands::project::{AppArg, Project as Repository};
use envsift_cli::config::Paths;
use envsift_cli::output::Output;
use opsb_common::{Project, describe, fake_token, stdout};
use serde_json::Value;

/// Two apps with something wrong of each kind. Returns the value that must stay secret.
fn broken() -> (Project, String) {
    let project = Project::empty();
    let token = fake_token("sk_live_");
    project.write(
        "package.json",
        r#"{ "name": "acme", "private": true, "workspaces": ["apps/*"] }"#,
    );
    let turbo = "{\n  // Shared by all apps\n  \"globalEnv\": [\n    \"API_KEY\",\n    \
                 \"WEB_ORIGIN\"\n  ]\n}\n";
    project.write("turbo.json", turbo);
    project.write(
        "apps/web/package.json",
        r#"{ "name": "web", "scripts": { "start": "next start" },
            "dependencies": { "next": "15" } }"#,
    );
    let code = "process.env.WEB_ORIGIN;\nprocess.env.STRIPE_SECRET_KEY;\n";
    project.write("apps/web/lib/env.ts", code);
    let env = format!("# Mine\nexport WEB_ORGIN={token} # {token}\n");
    project.write("apps/web/.env", &env);
    project.write("apps/web/.env.example", "WEB_ORIGIN=\n# Gone\nOLD_KEY=\n");
    project.write(
        "apps/api/package.json",
        r#"{ "name": "api", "scripts": { "start": "node index.js" } }"#,
    );
    project.write("apps/api/index.js", "process.env.API_KEY;\n");
    project.write("apps/api/.env.example", "API_KEY=\n");
    project.write("apps/api/.env", &format!("API_KEY={token}\n"));
    project.write(".gitignore", "node_modules");
    project.git(&["init", "--quiet", "--initial-branch=main"]);
    project.git(&["add", "apps/api"]);
    (project, token)
}

fn planned(project: &Project, only: &[FixKind]) -> (PathBuf, Vec<Fix>) {
    let ctx = Context {
        output: Output::plain(),
        paths: Paths {
            config: project.config(),
            state: project.config().join("state"),
        },
        root: project.root.clone(),
    };
    let repository = Repository::read(&ctx, &AppArg::default()).unwrap();
    let filter = Filter {
        names: Vec::new(),
        only: only.to_vec(),
    };
    let fixes = plan(&repository, &filter).unwrap();
    (repository.inventory.workspace.root.clone(), fixes)
}

fn titles(fixes: &[Fix]) -> Vec<&str> {
    fixes.iter().map(|fix| fix.title.as_str()).collect()
}

#[test]
fn plans_one_change_for_each_problem_without_values() {
    let (project, token) = broken();
    let (_, fixes) = planned(&project, &[]);
    let expected = [
        "Add 1 name to apps/web/.env.example",
        "Keep apps/web/.env out of git",
        "Add 1 name to `globalEnv` in turbo.json",
        "Take apps/api/.env out of git and keep it here",
        "Rename WEB_ORGIN to WEB_ORIGIN in apps/web/.env",
        "Remove 1 name from apps/web/.env.example",
    ];
    assert_eq!(titles(&fixes), expected);
    let safe: Vec<bool> = fixes.iter().map(|fix| fix.is_safe).collect();
    assert_eq!(safe, [true, true, true, false, false, false]);
    let json = serde_json::to_string(&fixes).unwrap();
    assert!(!json.contains(&token), "{json}");
    assert!(json.contains("WEB_ORGIN=…"), "{json}");
}

#[test]
fn yes_only_makes_the_changes_that_add_names() {
    let (project, token) = broken();
    let env = project.read("apps/web/.env");
    let output = project.envsift().args(["fix", "--yes"]).output().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains(&token), "{text}");
    let left = String::from_utf8(output.stderr).unwrap();
    assert!(left.contains("3 changes need a person"), "{left}");

    let example = project.read("apps/web/.env.example");
    let start = "WEB_ORIGIN=\n# Gone\nOLD_KEY=\n\n";
    assert!(example.starts_with(start), "{example}");
    assert!(example.ends_with("\nSTRIPE_SECRET_KEY=\n"), "{example}");
    let ignored = "node_modules\n/apps/web/.env\n";
    assert_eq!(project.read(".gitignore"), ignored);
    let turbo = project.read("turbo.json");
    let list = "// Shared by all apps\n  \"globalEnv\": [\n    \"API_KEY\",\n    \
                \"STRIPE_SECRET_KEY\",\n    \"WEB_ORIGIN\"\n  ]";
    assert!(turbo.contains(list), "{turbo}");
    assert_eq!(project.read("apps/web/.env"), env);
    let tracked = project.git(&["ls-files", "apps/api/.env"]);
    assert_eq!(tracked, "apps/api/.env\n");

    // Doing it again finds nothing more to add.
    let text = stdout(project.envsift().args(["fix", "--yes", "--json"]), 0);
    let output: Value = serde_json::from_str(&text).unwrap();
    let fixes = output["fixes"].as_array().unwrap();
    assert_eq!(fixes.len(), 3, "{text}");
    assert!(fixes.iter().all(|fix| fix["done"] == false), "{text}");
}

#[test]
fn a_dry_run_changes_nothing() {
    let (project, token) = broken();
    let paths = [".gitignore", "turbo.json", "apps/web/.env.example"];
    let before: Vec<String> = paths.iter().map(|path| project.read(path)).collect();
    let mut command = project.envsift();
    command.args(["fix", "--dry-run"]).env("COLUMNS", "80");
    let text = stdout(&mut command, 0);
    assert!(!text.contains(&token), "{text}");
    assert!(text.contains("+ STRIPE_SECRET_KEY="), "{text}");
    assert!(text.contains("- WEB_ORGIN=…"), "{text}");
    assert!(
        text.contains("$ git rm --cached -- apps/api/.env"),
        "{text}"
    );
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    let after: Vec<String> = paths.iter().map(|path| project.read(path)).collect();
    assert_eq!(after, before);

    let args = ["fix", "stripe", "--dry-run", "--json"];
    let text = stdout(project.envsift().args(args), 0);
    let output: Value = serde_json::from_str(&text).unwrap();
    let fixes = output["fixes"].as_array().unwrap();
    let kinds: Vec<&Value> = fixes.iter().map(|fix| &fix["kind"]).collect();
    assert_eq!(kinds, ["example", "turbo"]);
}

#[test]
fn a_person_can_make_the_other_changes() {
    let (project, token) = broken();
    let kinds = [FixKind::Git, FixKind::Rename, FixKind::Stale];
    let (root, fixes) = planned(&project, &kinds);
    assert_eq!(fixes.len(), 3);
    for fix in &fixes {
        apply(&root, fix).unwrap();
    }
    // The file is still here, git only forgot it.
    let env = format!("API_KEY={token}\n");
    assert_eq!(project.read("apps/api/.env"), env);
    assert_eq!(project.git(&["ls-files", "apps/api/.env"]), "");
    assert!(project.read(".gitignore").ends_with("\n/apps/api/.env\n"));
    let env = format!("# Mine\nexport WEB_ORIGIN={token} # {token}\n");
    assert_eq!(project.read("apps/web/.env"), env);
    assert_eq!(project.read("apps/web/.env.example"), "WEB_ORIGIN=\n");
}

/// A repository decides what its folders are called.
#[cfg(unix)]
#[test]
fn shown_commands_do_what_they_say_and_nothing_else() {
    let project = Project::empty();
    let env = format!("API_KEY={}\n", fake_token("sk_live_"));
    for folder in ["a b", "it's", "$(touch x)", "-rf", "new\nline"] {
        project.write(&format!("{folder}/.env"), &env);
    }
    project.git(&["init", "--quiet"]);
    project.git(&["add", "."]);
    let (root, fixes) = planned(&project, &[FixKind::Git]);
    let commands = fixes.iter().filter_map(|fix| fix.command.as_deref());
    let mut commands: Vec<&str> = commands.collect();
    commands.sort_unstable();
    let expected = [
        "git rm --cached -- '$(touch x)/.env'",
        "git rm --cached -- 'a b/.env'",
        r"git rm --cached -- 'it'\''s/.env'",
        "git rm --cached -- ./-rf/.env",
    ];
    assert_eq!(commands, expected);
    for command in commands {
        let mut shell = std::process::Command::new("sh");
        let shell = shell.args(["-c", command]).current_dir(&root);
        let output = shell.output().unwrap();
        assert!(output.status.success(), "{}", describe(&output));
    }
    assert!(!root.join("x").exists());
    assert_eq!(project.git(&["ls-files", "-z"]), "new\nline/.env\0");

    // No command is safe for the last one. The change itself needs no shell.
    let fix = fixes.iter().find(|fix| fix.command.is_none()).unwrap();
    apply(&root, fix).unwrap();
    assert_eq!(project.git(&["ls-files", "-z"]), "");
    assert!(!root.join(".gitignore").exists());
}

#[test]
fn a_person_decides_about_files_that_a_team_can_share() {
    let project = Project::empty();
    let shared = "apps/worker/.env.development";
    let key = format!("STRIPE_SECRET_KEY={}\nPORT=1\n", fake_token("sk_test_"));
    project.write(shared, &key);
    project.write("apps/api/.env.development", "PORT=1\n");
    project.write(".env", "PORT=1\n");
    project.git(&["init", "--quiet"]);
    let (root, fixes) = planned(&project, &[FixKind::Gitignore]);
    let expected = [
        "Keep .env out of git",
        "Keep apps/worker/.env.development out of git",
    ];
    assert_eq!(titles(&fixes), expected);
    assert!(fixes[0].is_safe);
    assert!(!fixes[1].is_safe);
    assert_eq!(fixes[1].names, ["STRIPE_SECRET_KEY"]);
    let warning = fixes[1].warning.as_deref().unwrap();
    assert!(warning.contains(&format!("{shared}.local")), "{warning}");

    stdout(project.envsift().args(["fix", "--yes"]), 0);
    assert_eq!(project.read(".gitignore"), "/.env\n");
    apply(&root, &fixes[1]).unwrap();
    let ignored = format!("/.env\n/{shared}\n");
    assert_eq!(project.read(".gitignore"), ignored);

    // A file that is in git already is not ignored on the side.
    project.write(".gitignore", "/.env\n");
    project.git(&["add", shared]);
    let (_, fixes) = planned(&project, &[FixKind::Gitignore, FixKind::Git]);
    assert_eq!(titles(&fixes), [""; 0]);
}

#[test]
fn agents_may_only_add_names() {
    let (project, _) = broken();
    let env = project.read("apps/web/.env");
    let mut command = project.envsift();
    command.env("AI_AGENT", "test").args(["fix", "--yes"]);
    stdout(&mut command, 0);
    assert!(project.read("turbo.json").contains("STRIPE_SECRET_KEY"));
    assert_eq!(project.read("apps/web/.env"), env);
}

#[test]
fn leaves_a_file_alone_that_changed_since_the_plan() {
    let (project, _) = broken();
    let (root, fixes) = planned(&project, &[FixKind::Rename, FixKind::Example]);
    let [example, rename] = fixes.as_slice() else {
        panic!("{:?}", titles(&fixes));
    };

    // Somebody gave the variable another value. That is not what a person said yes to.
    let changed = "# Mine\nexport WEB_ORGIN=another\n";
    project.write("apps/web/.env", changed);
    let error = apply(&root, rename).unwrap_err();
    assert_eq!(error.kind(), "changed");
    assert!(error.message().contains("apps/web/.env has changed"));
    assert_eq!(project.read("apps/web/.env"), changed);

    // Somebody else added the name already.
    let added = "WEB_ORIGIN=\nSTRIPE_SECRET_KEY=\n";
    project.write("apps/web/.env.example", added);
    assert_eq!(apply(&root, example).unwrap_err().kind(), "changed");
    assert_eq!(project.read("apps/web/.env.example"), added);

    // Other lines may change.
    let (root, fixes) = planned(&project, &[FixKind::Rename]);
    project.write("apps/web/.env", &format!("NEW=1\n{changed}"));
    apply(&root, &fixes[0]).unwrap();
    let expected = "NEW=1\n# Mine\nexport WEB_ORIGIN=another\n";
    assert_eq!(project.read("apps/web/.env"), expected);
}

#[test]
fn many_names_or_a_guess_are_not_added_without_a_person() {
    let project = Project::empty();
    project.write(
        "package.json",
        r#"{ "name": "acme", "dependencies": { "stripe": "20" } }"#,
    );
    let code = |count: usize| -> String {
        let names = (0..count).map(|number| format!("process.env.KEY_{number};\n"));
        names.collect()
    };
    let example = "STRIPE_OLD_PRICE=\nOLD=\n";
    project.write(".env.example", example);
    project.write("app.js", &code(11));
    let (root, fixes) = planned(&project, &[FixKind::Example, FixKind::Stale]);
    let [many, stale] = fixes.as_slice() else {
        panic!("{:?}", titles(&fixes));
    };
    assert_eq!((many.names.len(), many.is_safe), (11, false));
    assert!(many.warning.is_some());
    // `stripe` may read the other one by itself.
    assert_eq!(stale.names, ["OLD"]);
    let output = project.envsift().args(["fix", "--yes"]).output().unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(project.read(".env.example"), example);

    project.write("app.js", &code(10));
    let (_, fixes) = planned(&project, &[FixKind::Example]);
    assert!(fixes[0].is_safe);
    assert_eq!(fixes[0].warning, None);
    apply(&root, &fixes[0]).unwrap();
    assert!(project.read(".env.example").contains("KEY_9=\n"));
}

/// Moves a file out of the project and leaves a link to it. Returns where it is now.
#[cfg(unix)]
fn link_out(project: &Project, file: &str) -> PathBuf {
    let path = project.root.join(file);
    let outside = project.outside(&file.replace('/', "-"));
    fs::rename(&path, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    outside
}

/// The fixes of `fix --yes --json` when some of them fail.
#[cfg(unix)]
fn made_with_errors(project: &Project) -> Vec<Value> {
    let text = stdout(project.envsift().args(["fix", "--yes", "--json"]), 1);
    let mut output: Value = serde_json::from_str(&text).unwrap();
    let fixes = output["fixes"].as_array_mut().unwrap();
    fixes.retain(|fix| fix["isSafe"] == true);
    std::mem::take(fixes)
}

#[cfg(unix)]
#[test]
fn never_writes_through_a_link_out_of_the_repository() {
    let (project, _) = broken();
    let paths = ["apps/web/.env.example", ".gitignore", "turbo.json"];
    let paths = paths.map(|path| link_out(&project, path));
    let read = |path: &PathBuf| fs::read_to_string(path).unwrap();
    let before = paths.each_ref().map(read);
    let fixes = made_with_errors(&project);
    assert_eq!(fixes.len(), 3, "{fixes:?}");
    for fix in &fixes {
        assert_eq!(fix["done"], false, "{fix}");
        assert_eq!(fix["error"]["kind"], "outside", "{fix}");
        assert_eq!(fix["changes"], serde_json::json!([]), "{fix}");
    }
    assert_eq!(paths.each_ref().map(read), before);

    // The link can also name a file that does not exist yet.
    fs::remove_file(&paths[0]).unwrap();
    made_with_errors(&project);
    assert!(!paths[0].exists());
}

#[cfg(unix)]
#[test]
fn a_change_that_fails_does_not_hide_the_others() {
    let (project, _) = broken();
    link_out(&project, ".gitignore");
    let fixes = made_with_errors(&project);
    let made: Vec<(&Value, &Value)> = fixes.iter().map(|it| (&it["kind"], &it["done"])).collect();
    let made = serde_json::to_string(&made).unwrap();
    let expected = r#"[["example",true],["gitignore",false],["turbo",true]]"#;
    assert_eq!(made, expected);
    let message = ".gitignore is not part of the repository";
    assert_eq!(fixes[1]["error"]["message"], message);
    assert_eq!(fixes[0].get("error"), None);
    assert!(project.read("turbo.json").contains("STRIPE_SECRET_KEY"));

    let output = project.envsift().args(["fix", "--yes"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains(message), "{text}");
}

#[test]
fn makes_the_first_example_file() {
    let project = Project::empty();
    let code = "process.env.API_KEY;\nprocess.env.SITE_URL;\n";
    project.write("src/app.js", code);
    project.write(".gitignore", ".env*\n");
    project.git(&["init", "--quiet"]);
    let (root, fixes) = planned(&project, &[]);
    assert_eq!(titles(&fixes), ["Create .env.example with 2 names"]);
    let warning = fixes[0].warning.as_deref().unwrap();
    assert!(warning.contains("`!.env.example`"), "{warning}");
    apply(&root, &fixes[0]).unwrap();
    let text = fs::read_to_string(root.join(".env.example")).unwrap();
    assert!(text.contains("API_KEY=\n"), "{text}");
    assert!(text.contains("SITE_URL=\n"), "{text}");
    let (_, fixes) = planned(&project, &[]);
    assert_eq!(titles(&fixes), [""; 0]);
}
