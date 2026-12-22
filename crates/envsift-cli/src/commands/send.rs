//! `envsift send`: encrypt an env file to GitHub users' SSH keys.
//!
//! The recipients' keys come from GitHub (`/users/<user>/keys`, plus age keys from an
//! `envsift.pub` gist). The output is a link whose payload lives in the URL fragment, a
//! `.envsift` file, or a raw `.age` file that `age -d` can read. Before anything is encrypted the
//! person sees which variables go out and to which keys, and can leave some out.

use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use envsift_core::envfiles::{canonical, environment_of, is_env_file_name};
use envsift_core::parser::parse;
use envsift_core::rules::rules;
use envsift_crypto::github::{GitHub, KeySource, lookup_user};
use envsift_crypto::keys::PublicKey;
use envsift_crypto::send::{Header, LINK_PREFIX, Payload, PayloadKind, Terms};
use envsift_crypto::{seal, time};
use serde::Serialize;
use zeroize::Zeroizing;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{resolve, shown, write_public};
use crate::share::prompt::choose;
use crate::share::select::{Selection, assignments};
use crate::share::signer::{self, Signer};
use crate::share::{github_login, is_cut_key, live_keys, moment};
use crate::ui::{Column, Page, Pairs, Table, Text, dim, plural, prompt, strong};

/// The longest message Discord takes, which has the lowest limit of the common chats.
const CHAT_LIMIT: usize = 2000;

/// Answers to which variables to send.
const CHOOSE: &str = "Choose which ones";
const STOP: &str = "Stop, encrypt nothing";

/// The file that a long link becomes, and the answers to that question.
const ATTACHMENT: &str = "env.envsift";
const AS_FILE: &str = "Write env.envsift, a file to attach";
const AS_LINK: &str = "Print the link";

/// Arguments for `envsift send`.
#[derive(Debug, Clone, Args)]
pub struct SendArgs {
    /// File to send, or `-` for stdin (default: `.env`).
    #[arg(value_name = "FILE|-")]
    pub input: Option<String>,

    /// GitHub username of a recipient. Repeat for more recipients, or separate them with commas.
    #[arg(
        long = "to",
        value_name = "USER",
        required = true,
        value_delimiter = ','
    )]
    pub recipients: Vec<String>,

    /// Which variables to send.
    #[command(flatten)]
    pub select: Selection,

    /// Stop showing the values after this time: `30m`, `12h`, `7d` or `2w`.
    #[arg(long, value_name = "TIME", value_parser = lifetime)]
    pub expires: Option<Duration>,

    /// A message for the recipients, encrypted like the values.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,

    /// Sign with your SSH key, also when that needs its passphrase. Without this it is signed when
    /// nothing has to be asked and the key is on your GitHub profile.
    #[arg(long)]
    pub sign: bool,

    /// Do not sign.
    #[arg(long, conflicts_with = "sign")]
    pub no_sign: bool,

    /// SSH key to sign with (default: the one in ~/.ssh or in the ssh agent).
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Write the encrypted payload to FILE (`.age` writes a raw age file).
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,

    /// Print the link even when writing a file.
    #[arg(long)]
    pub print_link: bool,

    /// Your GitHub username, shown to recipients (default: ENVSIFT_GITHUB_USER,
    /// `git config --global github.user`, or the account of the GitHub CLI).
    #[arg(long, value_name = "USER")]
    pub from: Option<String>,

    /// Send every variable without asking.
    #[arg(short, long)]
    pub yes: bool,
}

/// Reads `30m`, `12h`, `7d` or `2w`.
fn lifetime(text: &str) -> Result<Duration, String> {
    let units = [('m', 60), ('h', 3600), ('d', 86_400), ('w', 604_800)];
    let read = units.iter().find_map(|(unit, seconds)| {
        let number: u16 = text.strip_suffix(*unit)?.parse().ok()?;
        (number > 0).then(|| Duration::from_secs(u64::from(number) * seconds))
    });
    read.ok_or_else(|| "use a number with m, h, d or w, such as 12h or 7d".to_owned())
}

/// What goes out.
struct Content {
    text: Zeroizing<String>,
    /// Names of the variables. Empty for a single value.
    names: Vec<String>,
}

impl Content {
    fn new(text: Zeroizing<String>) -> Self {
        let document = parse(&text);
        let names = document.keys().into_iter().map(str::to_owned).collect();
        Self { text, names }
    }

    fn kind(&self) -> PayloadKind {
        if self.names.is_empty() {
            PayloadKind::Value
        } else {
            PayloadKind::Env
        }
    }

    /// `3 variables`.
    fn count(&self) -> String {
        match self.names.len() {
            0 => "one value".to_owned(),
            count => plural(count, "variable"),
        }
    }

    /// Variables with a key over several lines that has no quotes, and their lines.
    fn cut_keys(&self) -> Vec<(String, usize)> {
        parse(&self.text)
            .unique_entries()
            .into_iter()
            .filter(|entry| is_cut_key(&entry.value))
            .map(|entry| (entry.key.clone(), entry.line))
            .collect()
    }

    /// Only the variables that the flags name.
    fn selected(self, select: &Selection) -> Result<Self, CliError> {
        if select.is_empty() {
            return Ok(self);
        }
        if self.names.is_empty() {
            return Err(CliError::Usage(
                "the input has no KEY=value lines to choose from".into(),
            ));
        }
        let names = select.pick(&self.names)?;
        Ok(self.only(names))
    }

    /// Only these variables, without the comments around them.
    fn only(&self, names: Vec<String>) -> Self {
        Self {
            text: assignments(&self.text, &names),
            names,
        }
    }

    /// Names of secrets in comments, such as an old key that somebody kept.
    fn secrets_in_comments(&self) -> Vec<String> {
        let mut found = Vec::new();
        let comments = self.text.lines().filter_map(|line| {
            let line = line.trim_start().strip_prefix('#')?;
            Some(line.trim_start_matches(['#', ' ']))
        });
        for comment in comments {
            for entry in parse(comment).entries {
                let is_secret = !entry.value.is_empty() && rules().is_secret_name(&entry.key);
                if is_secret && !found.contains(&entry.key) {
                    found.push(entry.key);
                }
            }
        }
        found
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecipientReport {
    user: String,
    #[serde(rename = "type")]
    key_type: &'static str,
    fingerprint: String,
}

/// Who the recipients see as the sender.
struct Sender {
    from: Option<String>,
    signer: Option<Signer>,
}

impl Sender {
    fn find(ctx: &Context, args: &SendArgs) -> Result<Self, CliError> {
        let named = args.from.as_deref();
        let named = named.map(|user| user.trim().trim_start_matches('@').to_owned());
        let from = named.or_else(github_login);
        let signer = match &from {
            // A raw age file has no room for a signature.
            _ if args.no_sign || is_raw(args) => None,
            Some(from) => signer::find(ctx, args.identity.as_deref(), from, args.sign)?,
            None if args.sign => {
                return Err(CliError::Usage(
                    "--sign needs your GitHub username so that recipients can check it".into(),
                )
                .next_step("pass `--from <USER>`, or sign in once with `gh auth login`"));
            }
            None => None,
        };
        Ok(Self { from, signer })
    }

    /// `octocat, signed with ~/.ssh/id_ed25519`.
    fn describe(&self) -> Text {
        match (&self.from, &self.signer) {
            (None, _) => dim("not given; `--from <USER>` adds your GitHub name"),
            (Some(from), None) => strong(from) + dim(", not signed"),
            (Some(from), Some(signer)) => {
                strong(from) + dim(format!(", signed with {}", signer.place))
            }
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendReport {
    to: Vec<String>,
    recipients: Vec<RecipientReport>,
    kind: PayloadKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    vars: Option<usize>,
    names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    signed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    out: Option<String>,
}

/// Runs `envsift send`.
pub fn run(ctx: &Context, args: &SendArgs) -> CommandResult {
    refuse_agents("send values to other people")?;
    let out = args.out.as_deref().map(|path| resolve(ctx, path));
    if let Some(out) = &out {
        check_out(ctx, args, out)?;
    }
    let content = Content::new(read_input(ctx, args.input.as_deref())?);
    let cut = content.cut_keys();
    let mut content = content.selected(&args.select)?;
    refuse_cut_keys(args, &cut, &content)?;
    let users = unique(&args.recipients);
    let github = GitHub::from_env(&process_env);
    let (recipients, report) = find_recipients(ctx, &github, &users)?;
    let expires = args.expires.map(|lifetime| lifetime.as_secs());
    let terms = Terms {
        expires: expires.map(|seconds| time::now_unix().saturating_add(seconds)),
        note: args.note.clone(),
    };
    let expires_at = terms.expires.map(time::iso8601_from_unix);
    let sender = Sender::find(ctx, args)?;

    preview(ctx, args, &content, &report, &sender, expires_at.as_deref());
    if can_choose(ctx, args, &content) {
        let question = "Which variables do you want to send?";
        let all = format!("All {}", content.names.len());
        match prompt::select(question, vec![all, CHOOSE.into(), STOP.into()])?.as_str() {
            CHOOSE => {
                let picked = choose(question, content.names.clone())?;
                let names = picked.into_iter().map(|at| content.names[at].clone());
                content = content.only(names.collect());
            }
            STOP => {
                ctx.output.note("Nothing encrypted.");
                return Ok(ExitStatus::Success);
            }
            _ => {}
        }
    }

    let payload = encrypt(ctx, args, &content, &recipients, &users, &terms, &sender)?;
    let link = if out.is_none() || args.print_link {
        Some(payload.to_link()?)
    } else {
        None
    };
    let file = match (&out, &link) {
        (None, Some(link)) => offer_file(ctx, args, link)?,
        _ => None,
    };
    let link = link.filter(|_| file.is_none());
    let out = out.or(file);
    if let Some(path) = &out {
        write_payload(path, &payload)?;
    }
    let header = payload.header.as_ref();

    if ctx.output.is_json() {
        ctx.output.json(&SendReport {
            to: users,
            recipients: report,
            kind: content.kind(),
            vars: Some(content.names.len()).filter(|count| *count > 0),
            names: content.names,
            from: header.and_then(|header| header.from.clone()),
            signed: header.is_some_and(|header| header.sig.is_some()),
            expires_at,
            link,
            out: out.map(|path| path.display().to_string()),
        })?;
        return Ok(ExitStatus::Success);
    }
    if let Some(path) = &out {
        ctx.output.success(&format!(
            "Encrypted {} for {}: {}",
            content.count(),
            users.join(", "),
            shown(path)
        ));
    }
    if let Some(link) = &link {
        ctx.output.line(link);
    }
    explain(ctx, link.as_deref(), out.as_deref(), expires_at.as_deref());
    Ok(ExitStatus::Success)
}

/// Offers a file when the link is too long for many chats. Returns where to write it.
fn offer_file(ctx: &Context, args: &SendArgs, link: &str) -> Result<Option<PathBuf>, CliError> {
    let path = resolve(ctx, Path::new(ATTACHMENT));
    let has_reader = prompt::interactive() && io::stdout().is_terminal();
    let is_asked = has_reader && !args.yes && !ctx.output.is_json() && !ctx.output.is_quiet();
    if link.len() <= CHAT_LIMIT || !is_asked || path.symlink_metadata().is_ok() {
        return Ok(None);
    }
    let question = format!(
        "The link has {} characters, too many for some chats. What do you want?",
        link.len()
    );
    let answer = prompt::select(&question, vec![AS_FILE, AS_LINK])?;
    Ok((answer == AS_FILE).then_some(path))
}

/// Stops before a key goes out of which the recipient would only get the first line.
fn refuse_cut_keys(
    args: &SendArgs,
    cut: &[(String, usize)],
    content: &Content,
) -> Result<(), CliError> {
    let sent = cut.iter().filter(|(name, _)| content.names.contains(name));
    let (names, lines): (Vec<&str>, Vec<String>) = sent
        .map(|(name, line)| (name.as_str(), format!("{name} on line {line}")))
        .unzip();
    if names.is_empty() {
        return Ok(());
    }
    Err(CliError::Usage(format!(
        "{} of {} is a key without quotes",
        lines.join(" and "),
        source(args)
    ))
    .why("programs only read its first line, and whoever opens it would get no more than that")
    .next_step(format!(
        "put a double quote before -----BEGIN and one behind the END line, or leave it out with \
         `--except {}`",
        names.join(",")
    )))
}

/// Checks that the flags fit the file to write.
fn check_out(ctx: &Context, args: &SendArgs, out: &Path) -> Result<(), CliError> {
    if is_age_path(out) && (args.sign || args.expires.is_some() || args.note.is_some()) {
        return Err(CliError::Usage(
            "a raw .age file has no room for a signature, a note or an end date".into(),
        )
        .next_step("use `--out <name>.envsift`"));
    }
    if canonical(out) == canonical(&input_path(ctx, args.input.as_deref())) {
        return Err(CliError::Usage(format!(
            "`--out` would overwrite {}, the file to send",
            shown(out)
        )));
    }
    Ok(())
}

/// Whether to ask which variables to send: only when a person can answer and nothing said so yet.
fn can_choose(ctx: &Context, args: &SendArgs, content: &Content) -> bool {
    content.names.len() > 1
        && args.select.is_empty()
        && !args.yes
        && !ctx.output.is_json()
        && !ctx.output.is_quiet()
        && prompt::interactive()
}

/// Shows what goes out and who can open it, on stderr because stdout is for the link.
fn preview(
    ctx: &Context,
    args: &SendArgs,
    content: &Content,
    recipients: &[RecipientReport],
    sender: &Sender,
    expires_at: Option<&str>,
) {
    let mut page = Page::new();
    let title = format!("{} from {}", content.count(), source(args));
    page.section("Encrypting", &title);
    if !content.names.is_empty() {
        page.line(content.names.join(", "));
    }
    page.section("For", "who holds one of these keys can open it");
    let mut table = Table::new([Column::new(""), Column::new(""), Column::new("")]);
    for key in recipients {
        table.row([
            strong(&key.user),
            Text::from(key.key_type),
            dim(&key.fingerprint),
        ]);
    }
    page.add(table);
    page.end_section();
    let mut rows = Pairs::new();
    if !is_raw(args) {
        rows.row("From", sender.describe());
    }
    if let Some(note) = &args.note {
        rows.row("Note", note);
    }
    if let Some(expires_at) = expires_at {
        rows.row("Expires", moment(expires_at));
    }
    if !rows.is_empty() {
        page.add(rows);
    }
    ctx.output.aside(&page);

    let pairs = parse(&content.text).into_pairs();
    let values = pairs
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    let live = live_keys(values);
    if !live.is_empty() {
        ctx.output.warn(&format!(
            "{} works on live data. Send a test key if that is enough.",
            live.join(", ")
        ));
    }
    let comments = content.secrets_in_comments();
    if !comments.is_empty() {
        ctx.output.warn(&format!(
            "Comments go along, also the ones with {}. `--only '*'` leaves comments out.",
            comments.join(", ")
        ));
    }
}

/// Says how the link or the file is opened and what its end date does.
fn explain(ctx: &Context, link: Option<&str>, file: Option<&Path>, expires_at: Option<&str>) {
    let out = ctx.output;
    if let Some(file) = file {
        let page = LINK_PREFIX.trim_end_matches('#');
        out.hint(&format!(
            "Attach {} to a message. It opens on {page} or with `envsift open <file>`.",
            shown(file)
        ));
    }
    if let Some(link) = link {
        out.hint("The secret is in the part after #, which browsers never send to a server.");
        out.hint("It opens in the browser, or with `envsift open`, which asks for the link.");
        if link.len() > CHAT_LIMIT {
            out.hint(&format!(
                "The link has {} characters, more than some chats take in one message. \
                 `--out env.envsift` writes a file instead.",
                link.len()
            ));
        }
    }
    if let Some(expires_at) = expires_at {
        out.hint(&format!(
            "From {} on, envsift and the website refuse to show the values. No server can delete \
             them, though: who has a key and kept the link can still decrypt it with other tools. \
             Replace secrets that must stop working.",
            moment(expires_at)
        ));
    }
}

fn encrypt(
    ctx: &Context,
    args: &SendArgs,
    content: &Content,
    recipients: &[PublicKey],
    users: &[String],
    terms: &Terms,
    sender: &Sender,
) -> Result<Payload, CliError> {
    let text = content.text.as_bytes();
    let mut payload = if is_raw(args) {
        Payload {
            packed: false,
            header: None,
            age: seal::encrypt(recipients, text)?,
        }
    } else {
        Payload::seal(recipients, text, terms)?
    };
    let mut header = Header::new(users.to_vec(), content.kind(), time::now_iso8601());
    header.vars = Some(content.names.len()).filter(|count| *count > 0);
    header.from.clone_from(&sender.from);
    if let Some(signer) = &sender.signer {
        match signer.sign(ctx.output, &payload.age) {
            Ok(signature) => header.set_signature(&signature),
            Err(error) if args.sign => return Err(error),
            Err(error) => {
                let reason = error.message();
                ctx.output.warn(&format!("Not signed: {reason}."));
            }
        }
    }
    payload.header = Some(header);
    Ok(payload)
}

/// How the input is called in messages.
fn source(args: &SendArgs) -> &str {
    match args.input.as_deref() {
        None => ".env",
        Some("-") => "stdin",
        Some(path) => path,
    }
}

/// The file to send, unless it is stdin.
fn input_path(ctx: &Context, input: Option<&str>) -> PathBuf {
    resolve(ctx, Path::new(input.unwrap_or(".env")))
}

fn read_input(ctx: &Context, input: Option<&str>) -> Result<Zeroizing<String>, CliError> {
    let mut text = Zeroizing::new(String::new());
    let path = input_path(ctx, input);
    let (what, read) = if input == Some("-") {
        ("stdin".to_owned(), io::stdin().read_to_string(&mut text))
    } else {
        let read = std::fs::File::open(&path).and_then(|mut file| file.read_to_string(&mut text));
        (shown(&path), read)
    };
    match read {
        Ok(_) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            Err(CliError::Usage(format!("{what} is not UTF-8 text")))
        }
        Err(error) => {
            let is_missing = input.is_none() && error.kind() == io::ErrorKind::NotFound;
            let error = CliError::io(format!("reading {what}"), error);
            let others = if is_missing {
                env_files(&ctx.root)
            } else {
                Vec::new()
            };
            Err(if others.is_empty() {
                error
            } else {
                error.next_step(format!("name the file to send: {}", others.join(", ")))
            })
        }
    }
}

/// Names of the env files in a folder that may hold values to send.
fn env_files(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_env_file_name(name) && environment_of(name) != "example")
        .collect();
    names.sort();
    names
}

fn unique(users: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for user in users {
        let user = user.trim().trim_start_matches('@');
        if !seen
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(user))
        {
            seen.push(user.to_owned());
        }
    }
    seen
}

fn find_recipients(
    ctx: &Context,
    source: &dyn KeySource,
    users: &[String],
) -> Result<(Vec<PublicKey>, Vec<RecipientReport>), CliError> {
    let mut recipients = Vec::new();
    let mut report = Vec::new();
    for user in users {
        let found = lookup_user(source, user)?;
        for warning in &found.warnings {
            ctx.output.warn(warning);
        }
        for (key, _) in &found.keys {
            report.push(RecipientReport {
                user: user.clone(),
                key_type: key.key_type().as_str(),
                fingerprint: key.fingerprint().to_owned(),
            });
            recipients.push(key.clone());
        }
    }
    Ok((recipients, report))
}

/// Whether the output is an age file without a header.
fn is_raw(args: &SendArgs) -> bool {
    args.out.as_deref().is_some_and(is_age_path)
}

fn is_age_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("age"))
}

fn write_payload(path: &Path, payload: &Payload) -> Result<(), CliError> {
    let bytes = if is_age_path(path) {
        payload.age.clone()
    } else {
        let mut text = payload.encode()?;
        text.push('\n');
        text.into_bytes()
    };
    write_public(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(text: &str) -> Content {
        Content::new(Zeroizing::new(text.to_owned()))
    }

    #[test]
    fn tells_env_files_from_single_values() {
        let env = content("A=1\nB=2\nA=3\n");
        assert_eq!(
            (env.kind(), env.count().as_str()),
            (PayloadKind::Env, "2 variables")
        );
        assert_eq!(content("just a token").kind(), PayloadKind::Value);
    }

    #[test]
    fn keeps_only_what_is_selected() {
        let select = Selection {
            except: vec!["B".into()],
            ..Selection::default()
        };
        let env = content("# API_KEY=old\nA=1 # one\nB=2\n")
            .selected(&select)
            .unwrap();
        assert_eq!(
            (env.text.as_str(), env.names.as_slice()),
            ("A=1\n", &["A".to_owned()][..])
        );
        assert!(content("just a token").selected(&select).is_err());
        assert!(
            content("just a token")
                .selected(&Selection::default())
                .is_ok()
        );
    }

    #[test]
    fn finds_secrets_in_comments() {
        let text = "# API_KEY=old\n  ## API_KEY=older\n#PORT=1\n# see API_KEY\n#DB_PASSWORD=\n";
        assert_eq!(content(text).secrets_in_comments(), ["API_KEY"]);
    }

    #[test]
    fn reads_how_long_a_link_lasts() {
        let seconds = |text: &str| lifetime(text).unwrap().as_secs();
        assert_eq!(seconds("30m"), 1800);
        assert_eq!(seconds("12h"), 43_200);
        assert_eq!((seconds("7d"), seconds("1w")), (604_800, 604_800));
        for bad in ["", "7", "d", "0d", "-1d", "7y", "1.5h", "99999d"] {
            assert!(lifetime(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn deduplicates_users() {
        let users = ["octocat", "@Octocat", " devtalan "].map(String::from);
        assert_eq!(unique(&users), ["octocat", "devtalan"]);
    }
}
