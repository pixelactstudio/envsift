//! Questions that wait for a person: "may this command use the production values?"
//!
//! A command that needs approval and has nobody to ask puts a [`Request`] in the state directory
//! and waits. A person answers it from any terminal with `envsift agent approve`, or in the
//! terminal app. An approval counts for exactly one run of exactly that command.
//!
//! A request whose agent has ended is not in the list any more. It can still be answered by its id
//! while it is open.
//!
//! The terminal app uses [`Approvals::list_pending`], [`Approvals::answer`],
//! [`Approvals::subscribe`] and [`Approvals::activity`].

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use envsift_core::time::{iso_from_unix, now_unix};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::agreed::{Agreed, Destination};
use super::audit::{self, Entry};
use super::caller::{Asker, Person};
use super::display::names;
use super::grants::{Grants, MAX_MINUTES, unix_from_iso};
use super::seal::Seal;
use crate::error::CliError;
use crate::share::failed;

/// File extension and kind of the sealed records.
const KIND: &str = "request";
/// Kind of the error when a request is not the one that the person saw.
pub const CHANGED: &str = "request_changed";
/// How long a question stays open, in seconds.
const OPEN_FOR: i64 = 15 * 60;
/// How long an answer counts when the command is not waiting for it any more, in seconds.
const ANSWER_FOR: i64 = 5 * 60;
/// Most questions that can wait at the same time, so nobody can bury a person in them.
const MAX_OPEN: usize = 20;
/// How often waiting commands and subscribers look for changes.
const POLL: Duration = Duration::from_millis(200);
/// Letters and digits that are easy to tell apart.
const ID_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
const ID_LEN: usize = 5;

/// What a command wants, as shown to the person who decides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// Absolute path of the project (the repository).
    pub project: String,
    /// Absolute path of the folder the command runs in.
    pub folder: String,
    /// `exec` or `mcp`.
    pub via: String,
    /// Who asks, for example `Claude Code`.
    pub caller: String,
    /// The environment whose values it gets.
    pub env: String,
    /// The command line, with secrets replaced.
    pub command: String,
    /// How many variables it gets.
    pub variables: usize,
    /// Their names. Empty in questions of an older version.
    #[serde(default)]
    pub names: Vec<String>,
    /// Names of the live keys among them.
    pub live_keys: Vec<String>,
    /// Environments that need a grant to run this without asking. Empty when the command has run,
    /// and the question is only about `destinations`.
    pub grants: Vec<String>,
    /// Names of the keys that it gets fakes for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fake: Vec<String>,
    /// Names of the secrets that it gets as they are, although it gets fakes where that works.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub real: Vec<String>,
    /// Where real keys may go from now on, when the person agrees.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<Destination>,
}

impl Question {
    /// What the name of the environment does not say: `linked to production` when its files are
    /// links, and `live keys: ...`.
    pub fn reasons(&self) -> Vec<String> {
        let mut others = self.grants.clone();
        others.retain(|env| *env != self.env);
        let mut reasons = Vec::new();
        if !others.is_empty() {
            reasons.push(format!("linked to {}", others.join(", ")));
        }
        if !self.live_keys.is_empty() {
            reasons.push(format!("live keys: {}", self.live_keys.join(", ")));
        }
        reasons
    }

    /// Whether the command has run, and wants to know where it may send keys next time.
    pub fn is_about_hosts(&self) -> bool {
        self.grants.is_empty()
    }

    /// The possible answers in a terminal.
    pub fn choices(&self, minutes: u32) -> String {
        if self.is_about_hosts() {
            return "[y] yes, from now on  [N] no:".to_owned();
        }
        let envs = self.grants.join(" and ");
        format!("[y] this command, once  [t] everything in {envs}, for {minutes} minutes  [N] no:")
    }

    /// The question in words, without the possible answers.
    pub fn text(&self) -> String {
        let hosts = self.destinations.iter().map(Destination::text);
        if self.is_about_hosts() {
            let hosts: Vec<String> = hosts.collect();
            return format!(
                "{} ran this:\n\n  {}\n\nin {}\n\nIt wants to {}.",
                capitalized(&self.caller),
                self.command,
                self.folder,
                hosts.join(",\nand to "),
            );
        }
        let mut lines = self.reasons();
        if !self.fake.is_empty() {
            lines.push(format!("fake keys: {}", names(&self.fake)));
        }
        if !self.real.is_empty() {
            lines.push(format!("real values: {}", names(&self.real)));
        }
        lines.extend(hosts.map(|host| format!("from now on it may {host}")));
        let mut notes = String::new();
        for line in lines {
            notes.push('\n');
            notes.push_str(&capitalized(&line));
        }
        let plural = if self.variables == 1 { "" } else { "s" };
        format!(
            "{} wants to run this with the {} values ({} variable{plural}):\n\n  {}\n\nin {}{notes}",
            capitalized(&self.caller),
            self.env,
            self.variables,
            self.command,
            self.folder,
        )
    }
}

/// `text` with a capital first letter.
pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// What a person decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Allow this command once.
    Once,
    /// Allow it, and everything else with these values for some minutes.
    For {
        /// 1 to [`MAX_MINUTES`].
        minutes: u32,
    },
    /// Do not allow it.
    Deny,
}

/// The answer to a request, as the waiting command sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Allowed,
    Denied,
}

/// One question in the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    /// Short id to type, for example `k3f9a`.
    pub id: String,
    /// When it was asked (RFC 3339, UTC).
    pub asked_at: String,
    /// When the question, or the answer to it, stops counting (RFC 3339, UTC).
    pub expires_at: String,
    #[serde(flatten)]
    pub question: Question,
    /// Hash of everything that must stay the same for the answer to count.
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<Answer>,
    /// Who uses the answer, as far as the system tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asker: Option<Asker>,
}

impl Request {
    /// Puts the requests of `project` first, and then the newest.
    pub fn sort(requests: &mut [Self], project: &Path) {
        let is_other = |it: &Self| !Path::new(&it.question.folder).starts_with(project);
        requests.sort_by(|a, b| {
            let by_project = is_other(a).cmp(&is_other(b));
            by_project
                .then_with(|| b.asked_at.cmp(&a.asked_at))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    /// Whether nobody would use the answer any more.
    fn is_gone(&self) -> bool {
        self.asker.as_ref().is_some_and(Asker::is_gone)
    }

    fn is_current(&self, now: i64) -> bool {
        unix_from_iso(&self.expires_at).is_some_and(|expires| now < expires)
    }
}

/// Something that happened, for the terminal app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A command waits for an answer.
    Asked(Request),
    /// The request with this id was answered or ran out.
    Closed(String),
    /// A command ran or was refused.
    Logged(Entry),
}

/// Events from [`Approvals::subscribe`]. They stop when this is dropped.
#[derive(Debug)]
pub struct Subscription {
    /// Receives the events. Requests that wait already come first.
    pub events: Receiver<Event>,
    _alive: Arc<()>,
}

/// The queue of one state directory. It holds the requests of every project.
#[derive(Debug, Clone)]
pub struct Approvals {
    state: PathBuf,
}

impl Approvals {
    /// The queue in the state directory `state`.
    pub fn new(state: &Path) -> Self {
        Self {
            state: state.to_path_buf(),
        }
    }

    /// The request `id` when it has no answer yet, also when its agent has ended: another one can
    /// run the same command.
    pub fn find(&self, id: &str) -> Option<Request> {
        self.read(&self.path(id))
            .filter(|request| request.answer.is_none())
    }

    /// Requests that wait for an answer, oldest first.
    pub fn list_pending(&self) -> Vec<Request> {
        let mut pending: Vec<Request> = self
            .current()
            .into_iter()
            .filter(|request| request.answer.is_none() && !request.is_gone())
            .collect();
        pending.sort_by(|a, b| (&a.asked_at, &a.id).cmp(&(&b.asked_at, &b.id)));
        pending
    }

    /// Answers the request that was on the person's screen. Only a person can do this.
    ///
    /// The answer is for `shown` and nothing else. An error of the kind [`CHANGED`] means that
    /// another question has its place by now: show that one and ask again.
    pub fn answer(
        &self,
        person: &Person,
        shown: &Request,
        decision: Decision,
    ) -> Result<Request, CliError> {
        let id = &shown.id;
        match self.find(id) {
            None => return Err(CliError::Usage(format!("no request `{id}` is waiting"))),
            Some(waiting) if waiting != *shown => {
                let message = format!("request `{id}` changed after you saw it");
                return Err(failed(CHANGED, message)
                    .why("your answer was for another question, so it does not count")
                    .next_step(format!(
                        "look at it again with `envsift agent approve {id}`"
                    )));
            }
            Some(_) => {}
        }
        let mut request = shown.clone();
        let now = now_unix();
        if let Decision::For { minutes } = decision {
            if minutes == 0 || minutes > MAX_MINUTES {
                return Err(CliError::Usage(format!(
                    "minutes must be between 1 and {MAX_MINUTES}"
                )));
            }
            let grants = Grants::for_base(&self.state, &request.question.project);
            for env in &request.question.grants {
                grants.grant(person, env, minutes, now)?;
            }
        }
        let destinations = &request.question.destinations;
        if decision != Decision::Deny && !destinations.is_empty() {
            let agreed = Agreed::for_base(&self.state, &request.question.project);
            agreed.add(person, destinations)?;
        }
        request.answer = Some(match decision {
            Decision::Deny => Answer::Denied,
            Decision::Once | Decision::For { .. } => Answer::Allowed,
        });
        request.expires_at = iso_from_unix(now + ANSWER_FOR);
        self.write(&request)?;
        Ok(request)
    }

    /// The last `limit` entries of the log, oldest first.
    pub fn activity(&self, limit: usize) -> Result<Vec<Entry>, CliError> {
        let mut entries = audit::read(&self.state)?;
        entries.drain(..entries.len().saturating_sub(limit));
        Ok(entries)
    }

    /// Starts watching the queue and the log in the background.
    pub fn subscribe(&self) -> Subscription {
        let (sender, events) = mpsc::channel();
        let alive = Arc::new(());
        let watched = Arc::downgrade(&alive);
        let queue = self.clone();
        let seen = self.log_len();
        thread::spawn(move || queue.watch(&sender, &watched, seen));
        Subscription {
            events,
            _alive: alive,
        }
    }

    fn log_len(&self) -> usize {
        audit::read(&self.state).map_or(0, |entries| entries.len())
    }

    fn watch(&self, sender: &Sender<Event>, alive: &Weak<()>, mut seen: usize) {
        let mut open: Vec<String> = Vec::new();
        while alive.strong_count() > 0 {
            let pending = self.list_pending();
            let mut events: Vec<Event> = open
                .iter()
                .filter(|id| !pending.iter().any(|request| request.id == **id))
                .map(|id| Event::Closed(id.clone()))
                .collect();
            let asked = pending
                .iter()
                .filter(|request| !open.contains(&request.id))
                .cloned()
                .map(Event::Asked);
            events.extend(asked);
            open = pending.into_iter().map(|request| request.id).collect();

            let entries = audit::read(&self.state).unwrap_or_default();
            // A shorter log means that a new file was started.
            let first_new = if entries.len() < seen { 0 } else { seen };
            seen = entries.len();
            events.extend(entries.into_iter().skip(first_new).map(Event::Logged));

            for event in events {
                if sender.send(event).is_err() {
                    return;
                }
            }
            thread::sleep(POLL);
        }
    }

    /// Puts a question in the queue. The same question is only asked once: while it waits, or
    /// after it was answered, the existing request is returned.
    pub(super) fn ask(&self, question: Question, fingerprint: &str) -> Result<Request, CliError> {
        let current = self.current();
        let is_same =
            |request: &&Request| request.fingerprint == fingerprint && request.question == question;
        let asker = Asker::find(&question.via);
        if let Some(known) = current.iter().find(is_same) {
            if known.answer.is_some() || !known.is_gone() {
                return Ok(known.clone());
            }
            let request = Request {
                asker,
                ..known.clone()
            };
            self.write(&request)?;
            return Ok(request);
        }
        let open = current.iter().filter(|request| request.answer.is_none());
        let (gone, open): (Vec<_>, Vec<_>) = open.partition(|request| request.is_gone());
        if gone.len() + open.len() >= MAX_OPEN {
            for request in gone {
                let _removed = fs::remove_file(self.path(&request.id));
            }
        }
        if open.len() >= MAX_OPEN {
            return Err(failed(
                "agent_not_granted",
                format!(
                    "{MAX_OPEN} requests already wait for a person; ask them to run \
                     `envsift agent approve` first"
                ),
            ));
        }
        let now = now_unix();
        let request = Request {
            id: new_id(),
            asked_at: iso_from_unix(now),
            expires_at: iso_from_unix(now + OPEN_FOR),
            question,
            fingerprint: fingerprint.to_owned(),
            answer: None,
            asker,
        };
        self.write(&request)?;
        Ok(request)
    }

    /// Waits up to `patience` for an answer to exactly the question in `asked`. An approval is
    /// used up by returning it.
    pub(super) fn wait(&self, asked: &Request, patience: Duration) -> Option<Answer> {
        let start = Instant::now();
        loop {
            let answer = self.take_answer(asked);
            if answer.is_some() || start.elapsed() >= patience {
                return answer;
            }
            thread::sleep(POLL);
        }
    }

    fn take_answer(&self, asked: &Request) -> Option<Answer> {
        let path = self.path(&asked.id);
        let is_same = |request: &Request| {
            request.fingerprint == asked.fingerprint && request.question == asked.question
        };
        let answer = self.read(&path).filter(is_same)?.answer?;
        if answer == Answer::Allowed {
            // Renaming works for one process only, so two runs cannot share one approval.
            let used = path.with_extension("used");
            fs::rename(&path, &used).ok()?;
            let _removed = fs::remove_file(used);
        }
        Some(answer)
    }

    /// Every request that still counts. Removes the ones that ran out.
    fn current(&self) -> Vec<Request> {
        let Ok(entries) = fs::read_dir(self.dir()) else {
            return Vec::new();
        };
        let now = now_unix();
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == KIND))
            .filter_map(|path| {
                let request = self.read_any(&path)?;
                if request.is_current(now) {
                    return Some(request);
                }
                let _removed = fs::remove_file(path);
                None
            })
            .collect()
    }

    fn dir(&self) -> PathBuf {
        self.state.join("approvals")
    }

    fn path(&self, id: &str) -> PathBuf {
        // Ids come from the command line; anything else must not become a path.
        let id: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
        self.dir().join(format!("{id}.{KIND}"))
    }

    fn read(&self, path: &Path) -> Option<Request> {
        self.read_any(path)
            .filter(|request| request.is_current(now_unix()))
    }

    fn read_any(&self, path: &Path) -> Option<Request> {
        let request: Request = Seal::open(&self.state).ok()?.read(path, KIND)?;
        // A copy under another name is not a second approval.
        (self.path(&request.id) == path).then_some(request)
    }

    fn write(&self, request: &Request) -> Result<(), CliError> {
        Seal::open(&self.state)?.write(&self.path(&request.id), KIND, request)
    }
}

fn new_id() -> String {
    Uuid::new_v4()
        .as_bytes()
        .iter()
        .take(ID_LEN)
        .map(|byte| char::from(ID_ALPHABET[usize::from(byte % 32)]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::audit::Outcome;

    const NOW: Duration = Duration::ZERO;

    fn question(command: &str) -> Question {
        Question {
            project: "/work/app".into(),
            folder: "/work/app/api".into(),
            via: "exec".into(),
            caller: "an unknown program".into(),
            env: "production".into(),
            command: command.into(),
            variables: 12,
            names: vec!["DATABASE_URL".into(), "STRIPE_SECRET_KEY".into()],
            live_keys: vec!["STRIPE_SECRET_KEY".into()],
            grants: vec!["production".into()],
            fake: Vec::new(),
            real: Vec::new(),
            destinations: Vec::new(),
        }
    }

    fn queue() -> (tempfile::TempDir, Approvals) {
        let state = tempfile::tempdir().unwrap();
        let queue = Approvals::new(state.path());
        (state, queue)
    }

    #[test]
    fn an_approval_counts_once() {
        let (_state, queue) = queue();
        let person = Person::for_tests();
        let request = queue.ask(question("npm test"), "one").unwrap();
        assert_eq!(queue.wait(&request, NOW), None);
        assert_eq!(queue.list_pending(), std::slice::from_ref(&request));
        // Asking again does not add a second question.
        assert_eq!(queue.ask(question("npm test"), "one").unwrap(), request);

        queue.answer(&person, &request, Decision::Once).unwrap();
        assert_eq!(queue.list_pending(), Vec::<Request>::new());
        let again = queue.ask(question("npm test"), "one").unwrap();
        assert_eq!(again.id, request.id);
        assert_eq!(queue.wait(&request, NOW), Some(Answer::Allowed));
        assert_eq!(queue.wait(&request, NOW), None);
        let next = queue.ask(question("npm test"), "one").unwrap();
        assert_ne!(next.id, request.id);
        assert_eq!(queue.wait(&next, NOW), None);
    }

    #[test]
    fn a_denial_stays_for_a_while() {
        let (_state, queue) = queue();
        let person = Person::for_tests();
        let request = queue.ask(question("npm test"), "one").unwrap();
        queue.answer(&person, &request, Decision::Deny).unwrap();
        for _ in 0..2 {
            let again = queue.ask(question("npm test"), "one").unwrap();
            assert_eq!(queue.wait(&again, NOW), Some(Answer::Denied));
        }
        let other = queue.ask(question("npm start"), "two").unwrap();
        assert_eq!(queue.wait(&other, NOW), None);
        let error = queue.answer(&person, &request, Decision::Once);
        assert!(error.is_err(), "a denied request was approved later");
    }

    #[test]
    fn approving_for_minutes_makes_a_grant() {
        let (state, queue) = queue();
        let person = Person::for_tests();
        let request = queue.ask(question("npm test"), "one").unwrap();
        let too_long = Decision::For { minutes: 100_000 };
        assert!(queue.answer(&person, &request, too_long).is_err());
        let decision = Decision::For { minutes: 15 };
        queue.answer(&person, &request, decision).unwrap();
        assert_eq!(queue.wait(&request, NOW), Some(Answer::Allowed));
        let grants = Grants::for_base(state.path(), "/work/app");
        assert!(grants.active("production", now_unix()).is_some());
    }

    #[test]
    fn ignores_answers_that_no_person_gave() {
        let (_state, queue) = queue();
        let person = Person::for_tests();
        let request = queue.ask(question("rm -rf /"), "evil").unwrap();
        let approved = queue.ask(question("npm test"), "good").unwrap();
        queue.answer(&person, &approved, Decision::Once).unwrap();

        let path = queue.path(&request.id);
        let text = fs::read_to_string(&path).unwrap();
        let harmless = text.replace("rm -rf /", "npm test");
        let answered = text.replace("\"evil\"", "\"evil\",\"answer\":\"allowed\"");
        assert_ne!(text, answered);
        let copied = fs::read_to_string(queue.path(&approved.id)).unwrap();
        for forged in [harmless, answered, copied] {
            fs::write(&path, &forged).unwrap();
            assert_eq!(queue.wait(&request, NOW), None, "{forged}");
        }
        assert_eq!(queue.list_pending(), Vec::<Request>::new());
        assert_eq!(queue.path("../../x"), queue.path("x"));
    }

    #[test]
    fn an_answer_is_only_for_the_question_that_was_shown() {
        let (state, queue) = queue();
        let person = Person::for_tests();
        let asked = queue.ask(question("rm -rf /"), "evil").unwrap();
        // Somebody who has the key swaps the question before the person answers.
        let mut harmless = asked.clone();
        harmless.question.command = "npm test".into();
        queue.write(&harmless).unwrap();
        let shown = queue.list_pending().remove(0);
        queue.answer(&person, &shown, Decision::Once).unwrap();
        assert_eq!(queue.wait(&asked, NOW), None);

        // Or while the person reads the question.
        let shown = queue.ask(question("npm test"), "good").unwrap();
        let mut changed = shown.clone();
        changed.question.grants.push("staging".into());
        queue.write(&changed).unwrap();
        for decision in [Decision::Once, Decision::For { minutes: 15 }] {
            let error = queue.answer(&person, &shown, decision).unwrap_err();
            assert_eq!(error.kind(), CHANGED);
        }
        let grants = Grants::for_base(state.path(), "/work/app");
        assert_eq!(grants.list(now_unix()), []);
        assert_eq!(queue.wait(&shown, NOW), None);
        // The new question can be answered once it was shown.
        let shown = queue.list_pending().remove(0);
        assert_eq!(shown, changed);
        queue.answer(&person, &shown, Decision::Once).unwrap();
        assert_eq!(queue.wait(&changed, NOW), Some(Answer::Allowed));
    }

    #[test]
    fn questions_run_out() {
        let (_state, queue) = queue();
        let mut request = queue.ask(question("npm test"), "one").unwrap();
        request.expires_at = iso_from_unix(now_unix() - 1);
        queue.write(&request).unwrap();
        assert_eq!(queue.list_pending(), Vec::<Request>::new());
        assert!(!queue.path(&request.id).exists());
    }

    #[test]
    fn this_project_comes_first_and_then_the_newest() {
        let (_state, queue) = queue();
        let mut all = Vec::new();
        for (id, folder, asked_at) in [
            ("a", "/work/other", "2026-12-22T10:00:03Z"),
            ("b", "/work/app/api", "2026-12-22T10:00:01Z"),
            ("c", "/work/app", "2026-12-22T10:00:02Z"),
            ("d", "/work/application", "2026-12-22T10:00:04Z"),
        ] {
            let mut request = queue.ask(question(id), id).unwrap();
            request.id = id.into();
            request.question.folder = folder.into();
            request.asked_at = asked_at.into();
            all.push(request);
        }
        Request::sort(&mut all, Path::new("/work/app"));
        let ids: Vec<&str> = all.iter().map(|request| request.id.as_str()).collect();
        assert_eq!(ids, ["c", "b", "d", "a"]);
    }

    #[cfg(unix)]
    #[test]
    fn questions_of_agents_that_ended_do_not_wait() {
        let (_state, queue) = queue();
        let person = Person::for_tests();
        let end = |request: &Request| {
            let ended = Request {
                asker: Some(Asker::gone()),
                ..request.clone()
            };
            queue.write(&ended).unwrap();
            ended
        };
        let asked = end(&queue.ask(question("npm test"), "one").unwrap());
        assert_eq!(queue.list_pending(), Vec::<Request>::new());
        // Another agent asks the same, and the id stays.
        let again = queue.ask(question("npm test"), "one").unwrap();
        assert_eq!(again.id, asked.id);
        assert_eq!(queue.list_pending(), std::slice::from_ref(&again));

        // With its id a person can still answer it, and the next run uses the answer.
        let ended = end(&again);
        assert_eq!(queue.find(&asked.id), Some(ended.clone()));
        queue.answer(&person, &ended, Decision::Once).unwrap();
        assert_eq!(queue.find(&asked.id), None);
        let next = queue.ask(question("npm test"), "one").unwrap();
        assert_eq!(queue.wait(&next, NOW), Some(Answer::Allowed));

        // They do not keep others from asking.
        for index in 0..MAX_OPEN {
            let command = format!("npm run {index}");
            end(&queue.ask(question(&command), &command).unwrap());
        }
        assert!(queue.ask(question("one more"), "more").is_ok());
        assert_eq!(queue.current().len(), 1);
    }

    #[test]
    fn too_many_questions_are_refused() {
        let (_state, queue) = queue();
        for index in 0..MAX_OPEN {
            let command = format!("npm run {index}");
            queue.ask(question(&command), &command).unwrap();
        }
        assert_eq!(queue.list_pending().len(), MAX_OPEN);
        assert!(queue.ask(question("one more"), "more").is_err());
    }

    #[test]
    fn subscribers_hear_about_everything() {
        let (state, queue) = queue();
        let person = Person::for_tests();
        let wait = Duration::from_secs(20);
        let first = queue.ask(question("npm test"), "one").unwrap();
        let subscription = queue.subscribe();
        let next = || subscription.events.recv_timeout(wait).unwrap();
        assert_eq!(next(), Event::Asked(first.clone()));
        queue.answer(&person, &first, Decision::Deny).unwrap();
        assert_eq!(next(), Event::Closed(first.id));
        let mut entry = Entry::new("exec", state.path(), "development", "npm", "npm test");
        entry.outcome = Outcome::Ran;
        audit::append(state.path(), &entry).unwrap();
        assert_eq!(next(), Event::Logged(entry.clone()));
        assert_eq!(queue.activity(5).unwrap(), [entry]);
    }

    #[test]
    fn says_what_is_asked() {
        let mut question = question("npm test");
        question.grants.push("staging".into());
        let text = question.text();
        for part in [
            "An unknown program wants to run",
            "production values (12 variables)",
            "\n  npm test\n",
            "/work/app/api",
            "\nLinked to staging\nLive keys: STRIPE_SECRET_KEY",
        ] {
            assert!(text.contains(part), "{part} is not in {text}");
        }
    }
}
