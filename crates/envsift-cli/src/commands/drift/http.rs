//! A small JSON-over-HTTPS client for platform APIs (`drift`) and GitHub comments (`check`).
//!
//! Requests carry names and tokens only, never env values. HTTP error statuses come back as
//! a [`Reply`] so callers can explain them.

use std::time::Duration;

use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(20);
const USER_AGENT: &str = concat!("envsift/", env!("CARGO_PKG_VERSION"));

/// HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// GET.
    Get,
    /// POST with a JSON body.
    Post,
    /// PATCH with a JSON body.
    Patch,
}

/// Status and body of a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// HTTP status.
    pub status: u16,
    /// Body text.
    pub body: String,
}

impl Reply {
    /// Whether the status is 2xx.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as JSON.
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_str(&self.body).map_err(|error| format!("unexpected response: {error}"))
    }
}

/// HTTP client with a timeout and envsift's user agent.
pub struct Http {
    agent: ureq::Agent,
}

impl Default for Http {
    fn default() -> Self {
        Self::new()
    }
}

impl Http {
    /// A client with a 20 second timeout.
    pub fn new() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        Self { agent }
    }

    /// Sends a request. `body` is JSON for POST and PATCH.
    pub fn request(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<Reply, String> {
        let result = match method {
            Method::Get => {
                let mut request = self.agent.get(url).header("User-Agent", USER_AGENT);
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request.call()
            }
            Method::Post | Method::Patch => {
                let mut request = if method == Method::Post {
                    self.agent.post(url)
                } else {
                    self.agent.patch(url)
                };
                request = request
                    .header("User-Agent", USER_AGENT)
                    .header("Content-Type", "application/json");
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request.send(body.unwrap_or("{}"))
            }
        };
        let mut response = result.map_err(|error| format!("request failed: {error}"))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|error| format!("reading the response failed: {error}"))?;
        Ok(Reply { status, body })
    }

    /// GET returning JSON; non-2xx statuses become an error that names `service`.
    pub fn get_json(
        &self,
        service: &str,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Value, String> {
        let reply = self.request(Method::Get, url, headers, None)?;
        expect_ok(service, &reply)?;
        reply.json()
    }

    /// POST returning JSON; non-2xx statuses become an error that names `service`.
    pub fn post_json(
        &self,
        service: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Value, String> {
        let reply = self.request(Method::Post, url, headers, Some(body))?;
        expect_ok(service, &reply)?;
        reply.json()
    }
}

/// Turns a non-2xx reply into a short error.
pub fn expect_ok(service: &str, reply: &Reply) -> Result<(), String> {
    match reply.status {
        status if (200..300).contains(&status) => Ok(()),
        401 | 403 => Err(format!(
            "{service} rejected the token (HTTP {}); check that it is valid and has access",
            reply.status
        )),
        404 => Err(format!(
            "{service} did not find the project (HTTP 404); check the linked project"
        )),
        status => Err(format!("{service} answered with HTTP {status}")),
    }
}
