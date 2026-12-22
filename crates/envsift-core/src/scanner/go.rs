//! Env reads in Go: `os.Getenv`, and the struct tags of config libraries such as `env:"API_KEY"`.

use super::UsageContext::Server;
use super::extract::{Group, Hit, apply, first_capture, is_upper_name, patterns};
use crate::comments::{Syntax, blank_literals};
use crate::text::{is_env_name, lines_with_offsets};

/// A struct or another block in one that is still open.
struct Block<'a> {
    /// Name of the type. Empty for a struct inside another one.
    name: &'a str,
    /// How many names there were before it.
    from: usize,
}

/// Every variable mentioned in `text`, which has no comments anymore.
pub(super) fn go(text: &str, hits: &mut Vec<Hit>) {
    apply(Group::Go, text, hits);
    if patterns(Group::GoTag).any(|tag| tag.regex.is_match(text)) {
        tags(text, hits);
    }
}

/// Names in struct tags. A prefix in the tag of a field counts for all fields of its struct.
///
/// shortcut: a prefix only reaches a type of the same file, and not the types in that one.
fn tags(text: &str, hits: &mut Vec<Hit>) {
    let skeleton = blank_literals(text, Syntax::Slashes);
    let mut blocks: Vec<Block<'_>> = Vec::new();
    // Each name with the type it is in, and types with the prefix of a field that has them.
    let mut found: Vec<(&str, Hit)> = Vec::new();
    let mut prefixes: Vec<(&str, String)> = Vec::new();
    for (offset, line) in lines_with_offsets(text) {
        let code = skeleton[offset..offset + line.len()].trim();
        let tag = Tag::read(line);
        let closed = code.starts_with('}').then(|| blocks.pop()).flatten();
        if let Some(block) = closed {
            for (_, hit) in &mut found[block.from..] {
                hit.name.insert_str(0, &tag.prefix);
            }
            continue;
        }
        let before = code.strip_suffix('{').map(words);
        let mut before = before.into_iter().flatten().filter(|word| *word != "type");
        let first = before.next().unwrap_or_default();
        let is_struct = first == "struct" || before.last() == Some("struct");
        if is_struct || (code.ends_with('{') && !blocks.is_empty()) {
            let name = if blocks.is_empty() { first } else { "" };
            let from = found.len();
            blocks.push(Block { name, from });
            continue;
        }
        if !tag.prefix.is_empty() {
            let field = code.split('`').next().map(words);
            let kind = field.into_iter().flatten().last();
            prefixes.push((kind.unwrap_or_default(), tag.prefix));
        }
        let owner = blocks.first().map_or("", |block| block.name);
        let names = tag.names.into_iter();
        found.extend(names.map(|(name, at)| (owner, Hit::new(&name, offset + at, Server))));
    }
    for (owner, hit) in found {
        let own = prefixes.iter().filter(|(kind, _)| *kind == owner);
        let own: Vec<&String> = own.map(|(_, prefix)| prefix).collect();
        if own.is_empty() {
            hits.push(hit);
            continue;
        }
        hits.extend(own.into_iter().map(|prefix| Hit {
            name: format!("{prefix}{}", hit.name),
            ..hit.clone()
        }));
    }
}

fn words(code: &str) -> impl Iterator<Item = &str> {
    code.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
}

/// What the tag of one field says.
#[derive(Default)]
struct Tag {
    /// Names with their offset in the line.
    names: Vec<(String, usize)>,
    /// What the names inside the field start with.
    prefix: String,
}

impl Tag {
    fn read(line: &str) -> Self {
        let mut tag = Self::default();
        if let Some((prefix, _)) = first_capture(Group::GoPrefix, line) {
            prefix.clone_into(&mut tag.prefix);
        } else if let Some((space, _)) = first_capture(Group::GoNamespace, line) {
            tag.prefix = format!("{space}_");
        }
        let mut found = Vec::new();
        apply(Group::GoTag, line, &mut found);
        for Hit { name, offset, .. } in found {
            // This library writes names in capitals itself.
            if line[..offset].ends_with("envconfig:\"") {
                tag.items(&name.to_ascii_uppercase(), offset);
            } else {
                tag.items(&name, offset);
            }
        }
        tag
    }

    /// `API_KEY,required`, `PORT,HTTP_PORT` and `, prefix=DB_`.
    fn items(&mut self, tag: &str, offset: usize) {
        let mut at = offset;
        for item in tag.split(',') {
            let name = item.trim();
            if let Some(prefix) = name.strip_prefix("prefix=") {
                prefix.clone_into(&mut self.prefix);
            }
            // The rest can be a default with commas in it.
            if name.contains('=') {
                break;
            }
            if is_env_name(name) && is_upper_name(name) {
                self.names.push((name.to_owned(), at));
            }
            at += item.len() + 1;
        }
    }
}
