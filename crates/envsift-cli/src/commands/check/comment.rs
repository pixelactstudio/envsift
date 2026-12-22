//! Sticky pull request comments, created on the first run and updated after that. The repository
//! has one, and so has each app that is checked by itself.
//!
//! Uses `GITHUB_TOKEN`, `GITHUB_REPOSITORY`, the pull request number from the event payload at
//! `GITHUB_EVENT_PATH`, and `GITHUB_API_URL` (default `https://api.github.com`).

use std::fs;

use serde_json::{Value, json};

use crate::commands::drift::http::{Http, Method, expect_ok};

/// Where to post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// API base URL without a trailing slash.
    pub api: String,
    /// `owner/repo`.
    pub repository: String,
    /// Pull request number.
    pub number: u64,
    /// Token with `pull-requests: write` (or `issues: write`).
    pub token: String,
}

/// What happened to the comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Posted {
    /// A new comment.
    Created,
    /// The existing comment was updated.
    Updated,
}

/// The pull request number in a GitHub event payload.
pub fn pull_request_number(event: &Value) -> Option<u64> {
    event["pull_request"]["number"]
        .as_u64()
        .or_else(|| event["issue"]["number"].as_u64())
        .or_else(|| event["number"].as_u64())
}

/// Builds the target from the GitHub Actions environment.
pub fn target_from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Target, String> {
    let var = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    let token = var("GITHUB_TOKEN")
        .or_else(|| var("GH_TOKEN"))
        .ok_or("set GITHUB_TOKEN to post the comment")?;
    let repository = var("GITHUB_REPOSITORY")
        .filter(|repository| repository.contains('/'))
        .ok_or("set GITHUB_REPOSITORY=owner/repo to post the comment")?;
    let event_path = var("GITHUB_EVENT_PATH").ok_or("GITHUB_EVENT_PATH is not set")?;
    let event = fs::read_to_string(&event_path)
        .map_err(|error| format!("could not read the event payload: {error}"))?;
    let event: Value = serde_json::from_str(&event)
        .map_err(|error| format!("the event payload is not JSON: {error}"))?;
    let number = pull_request_number(&event)
        .ok_or("this run is not for a pull request; no comment posted")?;
    let api = var("GITHUB_API_URL")
        .unwrap_or_else(|| "https://api.github.com".to_owned())
        .trim_end_matches('/')
        .to_owned();
    Ok(Target {
        api,
        repository,
        number,
        token,
    })
}

/// Creates the comment, or updates the one that starts with `marker`.
pub fn post(http: &Http, target: &Target, marker: &str, body: &str) -> Result<Posted, String> {
    let auth = format!("Bearer {}", target.token);
    let headers = [
        ("Authorization", auth.as_str()),
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let base = format!("{}/repos/{}/issues", target.api, target.repository);
    let payload = json!({ "body": body }).to_string();
    if let Some(id) = find_comment(http, &base, target.number, marker, &headers)? {
        let url = format!("{base}/comments/{id}");
        let reply = http.request(Method::Patch, &url, &headers, Some(&payload))?;
        expect_ok("GitHub", &reply)?;
        return Ok(Posted::Updated);
    }
    let url = format!("{base}/{}/comments", target.number);
    let reply = http.request(Method::Post, &url, &headers, Some(&payload))?;
    expect_ok("GitHub", &reply)?;
    Ok(Posted::Created)
}

fn find_comment(
    http: &Http,
    base: &str,
    number: u64,
    marker: &str,
    headers: &[(&str, &str)],
) -> Result<Option<u64>, String> {
    for page in 1..=20 {
        let url = format!("{base}/{number}/comments?per_page=100&page={page}");
        let comments = http.get_json("GitHub", &url, headers)?;
        let list = comments.as_array().map_or(&[][..], Vec::as_slice);
        let found = list
            .iter()
            .find(|comment| {
                comment["body"]
                    .as_str()
                    .is_some_and(|text| text.trim_start().starts_with(marker))
            })
            .and_then(|comment| comment["id"].as_u64());
        if found.is_some() {
            return Ok(found);
        }
        if list.len() < 100 {
            break;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pull_request_numbers() {
        assert_eq!(
            pull_request_number(&json!({ "pull_request": { "number": 7 } })),
            Some(7)
        );
        assert_eq!(
            pull_request_number(&json!({ "issue": { "number": 8 } })),
            Some(8)
        );
        assert_eq!(pull_request_number(&json!({ "number": 9 })), Some(9));
        assert_eq!(pull_request_number(&json!({ "ref": "main" })), None);
    }

    #[test]
    fn needs_a_token_and_repository() {
        let empty = |_: &str| -> Option<String> { None };
        let error = target_from_env(&empty).unwrap_err();
        assert!(error.contains("GITHUB_TOKEN"));
    }
}
