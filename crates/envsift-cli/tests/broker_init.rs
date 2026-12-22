//! `envsift agent init` on temporary projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use broker_common::{Project, run_expecting};

const FILES: [&str; 3] = [".mcp.json", ".claude/settings.json", "AGENTS.md"];

#[test]
fn init_shows_a_diff_and_is_idempotent() {
    let project = Project::empty();
    let (stdout, _) = run_expecting(project.envsift().args(["agent", "init", "--yes"]), 0);
    for file in FILES {
        assert!(
            stdout.contains(&format!("--- /dev/null\n+++ b/{file}\n")),
            "{stdout}"
        );
    }
    assert!(stdout.contains("+<!-- envsift:start -->"), "{stdout}");
    assert!(stdout.contains("Updated .mcp.json"), "{stdout}");

    let mcp: serde_json::Value = serde_json::from_str(&project.read(".mcp.json")).unwrap();
    assert_eq!(
        mcp["mcpServers"]["envsift"],
        serde_json::json!({ "command": "envsift", "args": ["mcp"] })
    );
    let settings = project.read(".claude/settings.json");
    let deny = settings.find("\"Read(.env.*)\"").unwrap();
    let except = settings.find("\"Read(!.env.example)\"").unwrap();
    assert!(deny < except, "{settings}");
    assert!(
        settings.contains("\"Bash(envsift agent grant*)\""),
        "{settings}"
    );
    let agents = project.read("AGENTS.md");
    assert_eq!(agents.matches("<!-- envsift:start -->").count(), 1);
    assert_eq!(agents.matches("<!-- envsift:end -->").count(), 1);

    let before: Vec<String> = FILES.iter().map(|file| project.read(file)).collect();
    let (again, _) = run_expecting(project.envsift().args(["agent", "init", "--yes"]), 0);
    assert!(again.contains("Agent setup is up to date."), "{again}");
    assert!(!again.contains("---"), "{again}");
    let after: Vec<String> = FILES.iter().map(|file| project.read(file)).collect();
    assert_eq!(before, after);
}

#[test]
fn init_keeps_existing_content() {
    let project = Project::empty();
    project.write(
        ".mcp.json",
        "{\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"other-server\"\n    }\n  },\n  \"zeta\": 1\n}\n",
    );
    project.write(
        ".claude/settings.json",
        "{\n  \"model\": \"x\",\n  \"permissions\": {\n    \"deny\": [\n      \"Read(./.env*)\",\n      \"Bash(rm -rf*)\"\n    ]\n  }\n}\n",
    );
    project.write(
        "AGENTS.md",
        "# Rules\n\nUse tabs.\n\n<!-- envsift:start -->\nold text\n<!-- envsift:end -->\n\n## More\n",
    );
    let (stdout, _) = run_expecting(project.envsift().args(["agent", "init", "--yes"]), 0);
    assert!(
        stdout.contains("--- a/.mcp.json\n+++ b/.mcp.json\n"),
        "{stdout}"
    );
    assert!(stdout.contains("-old text"), "{stdout}");

    let mcp = project.read(".mcp.json");
    let other = mcp.find("\"other\"").unwrap();
    let envsift = mcp.find("\"envsift\"").unwrap();
    let zeta = mcp.find("\"zeta\"").unwrap();
    assert!(other < envsift && envsift < zeta, "{mcp}");

    let settings = project.read(".claude/settings.json");
    assert!(settings.starts_with("{\n  \"model\": \"x\""), "{settings}");
    // The rule of earlier versions also blocked `.env.example`.
    assert!(!settings.contains("\"Read(./.env*)\""), "{settings}");
    assert!(settings.contains("\"Read(.env.*)\""), "{settings}");
    assert!(settings.contains("\"Bash(rm -rf*)\""), "{settings}");
    assert!(settings.contains("\"Bash(printenv*)\""), "{settings}");

    let agents = project.read("AGENTS.md");
    assert!(agents.starts_with("# Rules\n\nUse tabs.\n\n<!-- envsift:start -->\n"));
    assert!(
        agents.ends_with("<!-- envsift:end -->\n\n## More\n"),
        "{agents}"
    );
    assert!(!agents.contains("old text"), "{agents}");
    assert!(agents.contains("envsift exec -- <command>"), "{agents}");
}

#[test]
fn init_asks_before_writing() {
    let project = Project::empty();
    project.write("AGENTS.md", "# Rules\n");
    let (stdout, stderr) = run_expecting(project.envsift().args(["agent", "init"]), 2);
    assert!(stdout.contains("+++ b/AGENTS.md"), "{stdout}");
    assert!(stderr.contains("--yes"), "{stderr}");
    assert_eq!(project.read("AGENTS.md"), "# Rules\n");
    assert!(!project.root.join(".mcp.json").exists());
    assert!(!project.root.join(".claude").exists());
}

#[test]
fn init_refuses_broken_json() {
    let project = Project::empty();
    project.write(".mcp.json", "{ not json");
    let (_, stderr) = run_expecting(project.envsift().args(["agent", "init", "--yes"]), 3);
    assert!(stderr.contains(".mcp.json"), "{stderr}");
    assert_eq!(project.read(".mcp.json"), "{ not json");
    assert!(!project.root.join("AGENTS.md").exists());
}
