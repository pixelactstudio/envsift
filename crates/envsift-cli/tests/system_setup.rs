//! `envsift setup` in a real terminal: answer, stop, resume, go back, and what it says about
//! values that look wrong.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod opsb_common;
mod terminal;

use std::net::TcpListener;
use std::process::{Command, Output};

use opsb_common::{Project, describe};

fn in_terminal(project: &Project, args: &str, steps: &[(&str, &str)]) -> Output {
    terminal::in_terminal(project.envsift().args(args.split(' ')), steps)
}

#[test]
fn asks_which_app_when_there_are_several() {
    let project = Project::empty();
    project.write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
    for (app, port) in [("api", "4000"), ("web", "3000")] {
        let manifest = format!(r#"{{ "name": "{app}", "scripts": {{ "dev": "vite" }} }}"#);
        project.write(&format!("apps/{app}/package.json"), &manifest);
        project.write(
            &format!("apps/{app}/.env.example"),
            &format!("PORT={port}\n"),
        );
    }
    let run = in_terminal(
        &project,
        "setup",
        &[
            ("Which ones do you want to set up?", "web"),
            ("apps/web/.env", " \r"),
            ("Write these to apps/web/.env?", "\r"),
        ],
    );
    let screen = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    assert!(screen.contains("1 variable, not set up yet"), "{screen}");
    assert_eq!(project.read("apps/web/.env"), "PORT=3000\n");
    assert!(!project.root.join("apps/api/.env").exists());
}

#[test]
fn answers_are_saved_and_the_next_run_goes_on() {
    let project = Project::empty();
    project.write(
        ".env.example",
        "PORT=3000\n\n# Get it at https://pay.example/keys\nPAY_TOKEN=\nMAIL_TOKEN=\n",
    );

    // Stopping at the first question writes nothing, and says so.
    let stopped = in_terminal(&project, "setup", &[("Write these to .env?", "\u{3}")]);
    let screen = String::from_utf8_lossy(&stopped.stdout);
    assert_eq!(stopped.status.code(), Some(1), "{}", describe(&stopped));
    assert!(screen.contains("Nothing written to .env."), "{screen}");
    assert!(!project.root.join(".env").exists());

    let first = in_terminal(
        &project,
        "setup",
        &[
            ("Write these to .env?", "\r"),
            ("[1/2] PAY_TOKEN", "PAY_TOKEN=typed-by-hand\r"),
            ("[2/2] MAIL_TOKEN", "\u{3}"),
        ],
    );
    let screen = String::from_utf8_lossy(&first.stdout).into_owned();
    assert_eq!(first.status.code(), Some(1), "{}", describe(&first));
    assert!(screen.contains("https://pay.example/keys"), "{screen}");
    assert!(screen.contains("MAIL_TOKEN"), "{screen}");
    assert!(!screen.contains("typed-by-hand"), "{screen}");
    assert_eq!(project.read(".env"), "PORT=3000\nPAY_TOKEN=typed-by-hand\n");

    let second = in_terminal(
        &project,
        "setup --only *_TOKEN",
        &[
            ("[1/2] MAIL_TOKEN", "gen\r"),
            ("[2/2] PAY_TOKEN", "<\r"),
            ("[1/2] MAIL_TOKEN", "\r"),
            ("[2/2] PAY_TOKEN", "\u{1b}"),
        ],
    );
    assert_eq!(second.status.code(), Some(0), "{}", describe(&second));
    let env = project.read(".env");
    assert!(
        env.starts_with("PORT=3000\nPAY_TOKEN=typed-by-hand\nMAIL_TOKEN="),
        "{env}"
    );
    assert_eq!(env.lines().last().unwrap().len(), "MAIL_TOKEN=".len() + 64);
}

#[test]
fn points_out_values_that_look_wrong() {
    let project = Project::empty();
    project.write(
        ".env.example",
        "STRIPE_SECRET_KEY=\n# @type=url\nCALLBACK=\n",
    );
    let stripe = |kind: &str| format!("{kind}_{}", "0123456789abcdef".repeat(2));
    let publishable = stripe("pk_test");
    let typed = format!("{publishable}\r");
    let run = in_terminal(
        &project,
        "setup",
        &[
            ("[1/2] STRIPE_SECRET_KEY", typed.as_str()),
            ("this looks like a Stripe test publishable key", "\r"),
            ("[2/2] CALLBACK", "nope\r"),
            (
                "expected a URL",
                "\u{7f}\u{7f}\u{7f}\u{7f}https://shop.example/back\r",
            ),
        ],
    );
    let screen = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    assert!(!screen.contains(&publishable), "{screen}");
    // Enter again takes the value: a provider may change what its keys look like.
    assert_eq!(
        project.read(".env"),
        format!("STRIPE_SECRET_KEY={publishable}\nCALLBACK=https://shop.example/back\n")
    );

    let live = stripe("sk_live");
    let typed = format!("{live}\r");
    let run = in_terminal(
        &project,
        "setup --only STRIPE_SECRET_KEY",
        &[
            ("[1/1] STRIPE_SECRET_KEY", typed.as_str()),
            ("this key works on live data", "\r"),
        ],
    );
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    assert!(project.read(".env").contains(&live));
}

#[test]
fn offers_to_check_local_services() {
    let project = Project::empty();
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = unused.local_addr().unwrap();
    drop(unused);
    let url = format!("postgres://shop:shop@{address}/shop");
    project.write(".env.example", &format!("DATABASE_URL={url}\n"));
    let answers = |check: &str| {
        let steps = [
            ("Write these to .env?", "\r"),
            ("Check that the databases and services", check),
        ];
        let run = in_terminal(&project, "setup", &steps);
        std::fs::remove_file(project.root.join(".env")).unwrap();
        run
    };
    let declined = answers("n\r");
    assert_eq!(declined.status.code(), Some(0), "{}", describe(&declined));
    let checked = answers("\r");
    assert_eq!(checked.status.code(), Some(1), "{}", describe(&checked));
    let screen = String::from_utf8_lossy(&checked.stdout);
    let silent = format!("nothing answers on {address}");
    assert!(screen.contains(&silent), "{screen}");
}

#[test]
fn offers_to_write_the_example_file() {
    let project = Project::empty();
    project.write("mail.js", "send(process.env.MAIL_KEY);\n");
    let answer = |example: &str| {
        let steps = [
            ("[1/1] MAIL_KEY", "typed-by-hand\r"),
            ("Create .env.example with 1 name?", example),
        ];
        let run = in_terminal(&project, "setup", &steps);
        assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
        let screen = String::from_utf8_lossy(&run.stdout).into_owned();
        assert!(screen.contains("mail.js:1 reads it"), "{screen}");
        assert_eq!(project.read(".env"), "MAIL_KEY=typed-by-hand\n");
        std::fs::remove_file(project.root.join(".env")).unwrap();
    };
    answer("n\r");
    assert!(!project.root.join(".env.example").exists());
    answer("\r");
    assert_eq!(project.read(".env.example"), "MAIL_KEY=\n");
}

#[test]
fn asks_for_what_no_file_has_and_writes_only_that() {
    let project = Project::empty();
    project.write(
        "package.json",
        r#"{ "dependencies": { "next": "16.0.0" } }"#,
    );
    project.write(".env.example", "REGION=\nAPP_TOKEN=\n");
    project.write(".env.local", "REGION=eu\n");
    let steps = [("[1/1] APP_TOKEN", "typed-by-hand\r")];
    let run = in_terminal(&project, "setup --out new.env", &steps);
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    let screen = String::from_utf8_lossy(&run.stdout);
    assert!(
        screen.contains(".env.local has 1 of the values."),
        "{screen}"
    );
    assert_eq!(project.read("new.env"), "APP_TOKEN=typed-by-hand\n");
}

#[test]
fn asks_before_it_writes_into_a_file_in_git() {
    let project = Project::empty();
    project.write(".env.example", "PORT=3000\n");
    project.write(".env", "OTHER=1\n");
    project.init_git();
    let question = ".env is in git, so new values would be committed.";
    let run = in_terminal(&project, "setup", &[(question, "\r")]);
    assert_eq!(run.status.code(), Some(3), "{}", describe(&run));
    assert_eq!(project.read(".env"), "OTHER=1\n");

    let steps = [(question, "y\r"), ("Write these to .env?", "\r")];
    let run = in_terminal(&project, "setup", &steps);
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    assert_eq!(project.read(".env"), "OTHER=1\nPORT=3000\n");
    assert!(!project.root.join(".gitignore").exists());
}

#[test]
fn typed_answers_can_be_edited() {
    let project = Project::empty();
    project.write(".env.example", "API_TOKEN=\nREGION=\nLATER=\n");
    let run = in_terminal(
        &project,
        "setup",
        &[
            ("[1/3] API_TOKEN", "wrong\u{15}right\r"),
            ("[2/3] REGION", "junk\u{17}eu\r"),
            ("[3/3] LATER", "typed\u{1b}"),
        ],
    );
    // `LATER` is still needed.
    assert_eq!(run.status.code(), Some(1), "{}", describe(&run));
    assert_eq!(project.read(".env"), "API_TOKEN=right\nREGION=eu\n");
}

#[test]
fn a_narrow_terminal_works_and_is_left_as_it_was() {
    let project = Project::empty();
    project.write(".env.example", "STRIPE_SECRET_KEY=\n");
    let envsift = project.envsift();
    let mut shell = Command::new("sh");
    shell
        .args(["-c", "stty cols 40; \"$0\" setup; stty -a"])
        .arg(envsift.get_program())
        .current_dir(&project.root);
    for (name, value) in envsift.get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    let key = format!("pk_test_{}", "0123456789abcdef".repeat(2));
    let pasted = format!("\u{1b}[200~{key}\n\u{1b}[201~\r");
    let steps = [
        ("[1/1] STRIPE_SECRET_KEY", pasted.as_str()),
        ("anyway", "\r"),
    ];
    let run = terminal::in_terminal(&shell, &steps);
    let screen = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    assert!(!screen.contains(&key), "{screen}");
    assert_eq!(project.read(".env"), format!("STRIPE_SECRET_KEY={key}\n"));
    // The shell reads lines and shows what is typed again.
    assert!(screen.contains(" icanon "), "{screen}");
    assert!(screen.contains(" echo "), "{screen}");
}
