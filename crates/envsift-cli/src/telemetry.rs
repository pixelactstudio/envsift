//! Anonymous usage telemetry.
//!
//! One `cli command` event per run with the command name, result, a coarse duration bucket,
//! the version, OS, architecture and whether it ran in CI. Never env names, values, paths or
//! error messages. Events go to PostHog on a background thread with a short timeout; the
//! process waits at most [`EXIT_WAIT`] for it at exit and ignores every failure.
//!
//! Opt out with `envsift telemetry disable`, `ENVSIFT_TELEMETRY=0` or `DO_NOT_TRACK=1`.
//! Builds made with an empty `ENVSIFT_TELEMETRY_KEY` never send anything.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// PostHog event name.
pub const EVENT_NAME: &str = "cli command";
/// Value of the `$lib` property.
pub const LIB_NAME: &str = "envsift-cli";
/// Timeout for the HTTP request.
pub const SEND_TIMEOUT: Duration = Duration::from_millis(1500);
/// Longest time the process waits for the request at exit.
pub const EXIT_WAIT: Duration = Duration::from_millis(300);
/// Environment variable that turns telemetry off with `0`, `false`, `off` or `no`.
pub const OPT_OUT_ENV: &str = "ENVSIFT_TELEMETRY";
/// Cross-tool opt-out (<https://consoledonottrack.com>).
pub const DO_NOT_TRACK_ENV: &str = "DO_NOT_TRACK";

/// Shown once on stderr, the first time telemetry is active.
pub const NOTICE: &str = "envsift sends anonymous usage stats (command name, result, duration, \
                          OS). Never env names or values. Turn it off with `envsift telemetry \
                          disable` or ENVSIFT_TELEMETRY=0.";

const DEFAULT_KEY: &str = "phc_s7TYhXgTceKaeoojeBuw5cQSHzEouRjXeUTyMET3tqR9";
const DEFAULT_HOST: &str = "https://e.damnlabs.com";
const STATE_FILE: &str = "telemetry.json";

/// Where events go and with which project key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint<'a> {
    /// PostHog project key. Empty disables telemetry.
    pub key: &'a str,
    /// PostHog host, without a trailing path.
    pub host: &'a str,
}

impl Endpoint<'static> {
    /// The endpoint compiled into this binary.
    ///
    /// `ENVSIFT_TELEMETRY_KEY` (empty disables telemetry) or `ENVSIFT_POSTHOG_KEY` override the
    /// key and `ENVSIFT_POSTHOG_HOST` the host, at build time.
    pub fn built_in() -> Self {
        let key = option_env!("ENVSIFT_TELEMETRY_KEY")
            .or(option_env!("ENVSIFT_POSTHOG_KEY"))
            .unwrap_or(DEFAULT_KEY);
        let host = option_env!("ENVSIFT_POSTHOG_HOST").unwrap_or(DEFAULT_HOST);
        Self { key, host }
    }
}

impl Endpoint<'_> {
    /// PostHog batch endpoint.
    pub fn batch_url(&self) -> String {
        format!("{}/batch/", self.host.trim_end_matches('/'))
    }
}

/// Saved telemetry settings (`<config>/telemetry.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// Random install id (UUID v4). Not linked to the user.
    pub install_id: String,
    /// The user's choice from `envsift telemetry enable|disable`.
    pub enabled: bool,
}

impl State {
    /// New settings with a fresh install id, enabled.
    pub fn generate() -> Self {
        Self {
            install_id: uuid::Uuid::new_v4().to_string(),
            enabled: true,
        }
    }
}

/// Path of the settings file inside the config directory.
pub fn state_path(config_dir: &Path) -> PathBuf {
    config_dir.join(STATE_FILE)
}

/// Reads the saved settings. Missing or unreadable files count as "not set".
pub fn read_state(config_dir: &Path) -> Option<State> {
    let text = fs::read_to_string(state_path(config_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Saves the settings, creating the config directory if needed.
pub fn write_state(config_dir: &Path, state: &State) -> io::Result<()> {
    fs::create_dir_all(config_dir)?;
    let mut text = serde_json::to_string_pretty(state).map_err(io::Error::other)?;
    text.push('\n');
    fs::write(state_path(config_dir), text)
}

/// Why telemetry is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisabledReason {
    /// The binary was built without a key.
    NoKey,
    /// `ENVSIFT_TELEMETRY` is set to an off value.
    OptOutEnv,
    /// `DO_NOT_TRACK` is set.
    DoNotTrack,
    /// The user ran `envsift telemetry disable`.
    User,
}

impl DisabledReason {
    /// Stable code for `--json` output.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoKey => "build",
            Self::OptOutEnv => "env",
            Self::DoNotTrack => "do-not-track",
            Self::User => "user",
        }
    }

    /// Short explanation for people.
    pub fn describe(self) -> &'static str {
        match self {
            Self::NoKey => "this build has no telemetry key",
            Self::OptOutEnv => "ENVSIFT_TELEMETRY is set to an off value",
            Self::DoNotTrack => "DO_NOT_TRACK is set",
            Self::User => "turned off with `envsift telemetry disable`",
        }
    }
}

/// Whether telemetry is on, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Events are sent.
    Enabled,
    /// Nothing is sent.
    Disabled(DisabledReason),
}

fn is_off(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    matches!(value.as_str(), "0" | "false" | "off" | "no")
}

fn is_on(value: &str) -> bool {
    !value.trim().is_empty() && !is_off(value)
}

/// Reads the opt-out environment variables.
pub fn env_opt_out<F>(lookup: &F) -> Option<DisabledReason>
where
    F: Fn(&str) -> Option<String>,
{
    if lookup(OPT_OUT_ENV).is_some_and(|value| is_off(&value)) {
        return Some(DisabledReason::OptOutEnv);
    }
    if lookup(DO_NOT_TRACK_ENV).is_some_and(|value| is_on(&value)) {
        return Some(DisabledReason::DoNotTrack);
    }
    None
}

/// Combines the build key, the environment and the saved settings.
pub fn decide(key: &str, env: Option<DisabledReason>, state: Option<&State>) -> Decision {
    if key.is_empty() {
        return Decision::Disabled(DisabledReason::NoKey);
    }
    if let Some(reason) = env {
        return Decision::Disabled(reason);
    }
    if state.is_some_and(|state| !state.enabled) {
        return Decision::Disabled(DisabledReason::User);
    }
    Decision::Enabled
}

/// Coarse duration bucket: `<100`, `<1s`, `<10s` or `10s+`.
pub fn duration_bucket(duration: Duration) -> &'static str {
    if duration < Duration::from_millis(100) {
        "<100"
    } else if duration < Duration::from_secs(1) {
        "<1s"
    } else if duration < Duration::from_secs(10) {
        "<10s"
    } else {
        "10s+"
    }
}

/// What happened in one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandEvent {
    /// Full command name, for example `key publish`.
    pub command: &'static str,
    /// Error code when the command failed, see [`crate::error::CliError::kind`].
    pub error_kind: Option<&'static str>,
    /// How long the command took.
    pub duration: Duration,
}

/// Facts about the machine that go with every event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Environment {
    /// envsift version.
    pub version: &'static str,
    /// Operating system, for example `linux`.
    pub os: &'static str,
    /// CPU architecture, for example `x86_64`.
    pub arch: &'static str,
    /// Whether the `CI` variable is set.
    pub ci: bool,
}

impl Environment {
    /// Detects the environment of this process.
    pub fn detect<F>(lookup: &F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            ci: lookup("CI").is_some_and(|value| is_on(&value)),
        }
    }
}

/// Builds the PostHog batch request body.
pub fn build_payload(
    key: &str,
    install_id: &str,
    event: &CommandEvent,
    environment: &Environment,
) -> serde_json::Value {
    let result = if event.error_kind.is_some() {
        "error"
    } else {
        "success"
    };
    serde_json::json!({
        "api_key": key,
        "batch": [{
            "event": EVENT_NAME,
            "distinct_id": install_id,
            "properties": {
                "command": event.command,
                "result": result,
                "error_kind": event.error_kind,
                "duration_ms_bucket": duration_bucket(event.duration),
                "version": environment.version,
                "os": environment.os,
                "arch": environment.arch,
                "ci": environment.ci,
                "$lib": LIB_NAME,
                "$process_person_profile": false,
            },
        }],
    })
}

/// Sends a request body. Swapped out in tests so they never touch the network.
pub trait Transport: Send + 'static {
    /// Posts `body` (JSON) to `url`.
    fn send(&self, url: &str, body: &str) -> Result<(), String>;
}

/// HTTPS transport with a [`SEND_TIMEOUT`] timeout.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpTransport;

impl Transport for HttpTransport {
    fn send(&self, url: &str, body: &str) -> Result<(), String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(SEND_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        agent
            .post(url)
            .header("Content-Type", "application/json")
            .send(body)
            .map(|_response| ())
            .map_err(|error| error.to_string())
    }
}

/// A request running on a background thread.
#[derive(Debug)]
pub struct PendingSend {
    done: mpsc::Receiver<()>,
}

impl PendingSend {
    /// Waits until the request finished or `limit` passed, whichever comes first.
    pub fn wait(self, limit: Duration) {
        // A timeout or a dropped sender both mean "stop waiting".
        let _finished = self.done.recv_timeout(limit);
    }
}

fn send_in_background<T: Transport>(transport: T, url: String, body: String) -> PendingSend {
    let (sender, receiver) = mpsc::channel();
    let _detached = thread::spawn(move || {
        // Telemetry failures are silent by design.
        let _sent = transport.send(&url, &body);
        let _notified = sender.send(());
    });
    PendingSend { done: receiver }
}

/// Records one command run.
///
/// Returns `None` when telemetry is off. The first time it is on, the settings file is created
/// and `notice` is called with [`NOTICE`].
pub fn record<T, F, N>(
    config_dir: &Path,
    endpoint: Endpoint<'_>,
    lookup: &F,
    event: &CommandEvent,
    transport: T,
    notice: N,
) -> Option<PendingSend>
where
    T: Transport,
    F: Fn(&str) -> Option<String>,
    N: FnOnce(&str),
{
    let saved = read_state(config_dir);
    let decision = decide(endpoint.key, env_opt_out(lookup), saved.as_ref());
    if decision != Decision::Enabled {
        return None;
    }
    let state = if let Some(state) = saved {
        state
    } else {
        let state = State::generate();
        write_state(config_dir, &state).ok()?;
        notice(NOTICE);
        state
    };
    let environment = Environment::detect(lookup);
    let payload = build_payload(endpoint.key, &state.install_id, event, &environment);
    Some(send_in_background(
        transport,
        endpoint.batch_url(),
        payload.to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    const TEST_ENDPOINT: Endpoint<'static> = Endpoint {
        key: "phc_test",
        host: "http://127.0.0.1:9/",
    };

    type Sent = Arc<Mutex<Vec<(String, String)>>>;

    #[derive(Clone, Default)]
    struct RecordingTransport {
        sent: Sent,
    }

    impl Transport for RecordingTransport {
        fn send(&self, url: &str, body: &str) -> Result<(), String> {
            let mut sent = self.sent.lock().map_err(|error| error.to_string())?;
            sent.push((url.to_owned(), body.to_owned()));
            Ok(())
        }
    }

    fn no_env(_name: &str) -> Option<String> {
        None
    }

    fn event() -> CommandEvent {
        CommandEvent {
            command: "key publish",
            error_kind: None,
            duration: Duration::from_millis(250),
        }
    }

    #[test]
    fn buckets_durations() {
        assert_eq!(duration_bucket(Duration::from_millis(5)), "<100");
        assert_eq!(duration_bucket(Duration::from_millis(250)), "<1s");
        assert_eq!(duration_bucket(Duration::from_secs(3)), "<10s");
        assert_eq!(duration_bucket(Duration::from_secs(60)), "10s+");
    }

    #[test]
    fn reads_opt_out_variables() {
        let off = |name: &str| (name == OPT_OUT_ENV).then(|| "0".to_owned());
        assert_eq!(env_opt_out(&off), Some(DisabledReason::OptOutEnv));

        let dnt = |name: &str| (name == DO_NOT_TRACK_ENV).then(|| "1".to_owned());
        assert_eq!(env_opt_out(&dnt), Some(DisabledReason::DoNotTrack));

        let on = |name: &str| (name == OPT_OUT_ENV).then(|| "1".to_owned());
        assert_eq!(env_opt_out(&on), None);
        assert_eq!(env_opt_out(&no_env), None);
    }

    #[test]
    fn decides_in_priority_order() {
        let disabled = State {
            install_id: "id".into(),
            enabled: false,
        };
        let no_key = decide("", None, None);
        assert_eq!(no_key, Decision::Disabled(DisabledReason::NoKey));
        let env = decide("key", Some(DisabledReason::DoNotTrack), None);
        assert_eq!(env, Decision::Disabled(DisabledReason::DoNotTrack));
        let user = decide("key", None, Some(&disabled));
        assert_eq!(user, Decision::Disabled(DisabledReason::User));
        assert_eq!(decide("key", None, None), Decision::Enabled);
    }

    #[test]
    fn payload_has_only_coarse_properties() {
        let environment = Environment {
            version: "1.2.3",
            os: "linux",
            arch: "x86_64",
            ci: true,
        };
        let failed = CommandEvent {
            error_kind: Some("not_implemented"),
            ..event()
        };
        let payload = build_payload("phc_test", "install-id", &failed, &environment);

        assert_eq!(payload["api_key"], "phc_test");
        let entry = &payload["batch"][0];
        assert_eq!(entry["event"], EVENT_NAME);
        assert_eq!(entry["distinct_id"], "install-id");
        let properties = entry["properties"].as_object().unwrap();
        let mut names: Vec<&str> = properties.keys().map(String::as_str).collect();
        names.sort_unstable();
        let expected = [
            "$lib",
            "$process_person_profile",
            "arch",
            "ci",
            "command",
            "duration_ms_bucket",
            "error_kind",
            "os",
            "result",
            "version",
        ];
        assert_eq!(names, expected);
        assert_eq!(properties["command"], "key publish");
        assert_eq!(properties["result"], "error");
        assert_eq!(properties["error_kind"], "not_implemented");
        assert_eq!(properties["duration_ms_bucket"], "<1s");
        assert_eq!(properties["$lib"], LIB_NAME);
        assert_eq!(properties["$process_person_profile"], false);
    }

    #[test]
    fn first_run_creates_state_shows_notice_and_sends() {
        let config = tempfile::tempdir().unwrap();
        let transport = RecordingTransport::default();
        let sent = Arc::clone(&transport.sent);
        let mut notices = Vec::new();

        let pending = record(
            config.path(),
            TEST_ENDPOINT,
            &no_env,
            &event(),
            transport,
            |text| notices.push(text.to_owned()),
        );
        pending.unwrap().wait(Duration::from_secs(5));

        assert_eq!(notices, [NOTICE]);
        let state = read_state(config.path()).unwrap();
        assert!(state.enabled);
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let (url, body) = &sent[0];
        assert_eq!(url, "http://127.0.0.1:9/batch/");
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["batch"][0]["distinct_id"], state.install_id.as_str());
        assert_eq!(body["batch"][0]["properties"]["result"], "success");
    }

    #[test]
    fn later_runs_reuse_the_install_id_without_notice() {
        let config = tempfile::tempdir().unwrap();
        let state = State::generate();
        write_state(config.path(), &state).unwrap();
        let transport = RecordingTransport::default();
        let sent = Arc::clone(&transport.sent);

        let pending = record(
            config.path(),
            TEST_ENDPOINT,
            &no_env,
            &event(),
            transport,
            |_text| panic!("the notice is shown only once"),
        );
        pending.unwrap().wait(Duration::from_secs(5));

        let sent = sent.lock().unwrap();
        let body: serde_json::Value = serde_json::from_str(&sent[0].1).unwrap();
        assert_eq!(body["batch"][0]["distinct_id"], state.install_id.as_str());
    }

    #[test]
    fn never_sends_when_disabled() {
        let config = tempfile::tempdir().unwrap();
        let transport = RecordingTransport::default();
        let sent = Arc::clone(&transport.sent);
        let off = |name: &str| (name == OPT_OUT_ENV).then(|| "0".to_owned());

        let pending = record(
            config.path(),
            TEST_ENDPOINT,
            &off,
            &event(),
            transport.clone(),
            |_text| panic!("no notice when disabled"),
        );
        assert!(pending.is_none());
        assert!(read_state(config.path()).is_none());

        let user_off = State {
            install_id: "id".into(),
            enabled: false,
        };
        write_state(config.path(), &user_off).unwrap();
        let pending = record(
            config.path(),
            TEST_ENDPOINT,
            &no_env,
            &event(),
            transport,
            |_text| panic!("no notice when disabled"),
        );
        assert!(pending.is_none());
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn batch_url_trims_the_trailing_slash() {
        let endpoint = Endpoint {
            key: "k",
            host: "https://e.damnlabs.com/",
        };
        assert_eq!(endpoint.batch_url(), "https://e.damnlabs.com/batch/");
    }
}
