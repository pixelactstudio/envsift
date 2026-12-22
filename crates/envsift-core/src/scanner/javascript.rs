//! Env reads in JavaScript and TypeScript, also inside Vue, Svelte and Astro files.
//!
//! Everything starts at an env object such as `process.env`. Either a name follows it, or the
//! object goes somewhere: into a pattern (`const { A } = process.env`), into a variable
//! (`const env = process.env`) or into a schema (`z.object({ A: ... }).parse(process.env)`).
//! A function that reads `process.env[name]` makes every call of it with a name a read.

use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;

use super::UsageContext::{self, Client, Server};
use super::clues::{Condition, Source};
use super::extract::{
    Group, Hit, apply, first_capture, group_matches, is_upper_name, names, patterns,
};
use crate::comments::{Syntax, blank_literals};

/// Variables Vite always defines; they are not read from env files.
const VITE_BUILTINS: &[&str] = &["BASE_URL", "DEV", "MODE", "PROD", "SSR"];

/// Bytes before an env object in which the variable or pattern it is assigned to is searched.
const LOOK_BACK: usize = 300;

/// What code does with a text. Behind any other member of a name in a Worker's env, the name is a
/// database, a queue or another binding.
const TEXT_MEMBERS: &[&str] = &[
    "at",
    "charAt",
    "concat",
    "endsWith",
    "includes",
    "indexOf",
    "length",
    "match",
    "replace",
    "replaceAll",
    "slice",
    "split",
    "startsWith",
    "substring",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
];

/// Every variable mentioned in `text`, which has no comments anymore.
pub(super) fn javascript(text: &str, hits: &mut Vec<Hit>, source: &mut Source) {
    // Only needed where brackets have to be matched.
    let skeleton = LazyCell::new(|| blank_literals(text, Syntax::Slashes));
    let is_worker = group_matches(Group::Worker, text);
    // Variables that hold the env, and whether it is the one of a Worker.
    let worker_aliases = if is_worker {
        names(Group::WorkerAlias, text)
    } else {
        Vec::new()
    };
    let mut aliases: BTreeMap<&str, bool> = worker_aliases
        .iter()
        .map(|it| (it.as_str(), true))
        .collect();
    aliases.extend(named_objects(text).into_iter().map(|name| (name, false)));
    let mut is_passed_on = false;
    let mut has_dynamic_read = text.contains("Deno.env");

    let objects = patterns(Group::JsObject).map(|it| (it, false));
    let worker_objects = patterns(Group::WorkerObject).filter(|_| is_worker);
    for (compiled, in_worker) in objects.chain(worker_objects.map(|it| (it, true))) {
        for object in compiled.regex.find_iter(text) {
            let context = compiled.context;
            let mut add = |name: &str, offset: usize| {
                if in_worker {
                    worker_name(text, (name, offset), hits, source);
                } else if context != Client || !VITE_BUILTINS.contains(&name) {
                    hits.push(Hit::new(name, offset, context));
                }
            };
            if let Some((name, offset)) = member(text, object.end()) {
                if !is_replaced(text, object.start(), offset + name.len()) {
                    add(name, offset);
                }
                continue;
            }
            let after = text[object.end()..].trim_start();
            has_dynamic_read |= after.starts_with(['[', '!', '?']) || after.starts_with("as ");
            let before = before(text, object.start());
            if let Some((name, offset)) = first_capture(Group::JsIn, before) {
                add(name, object.start() - before.len() + offset);
            } else if let Some(close) = pattern_end(text, object.start()) {
                for (name, offset) in pattern_names(text, &skeleton, close) {
                    add(name, offset);
                }
            } else {
                is_passed_on = true;
                if let Some((name, _)) = first_capture(Group::JsAlias, before) {
                    *aliases.entry(name).or_insert(in_worker) &= in_worker;
                }
            }
        }
    }

    for (alias, in_worker) in aliases {
        for (at, _) in text.match_indices(alias) {
            let end = at + alias.len();
            if !is_whole_name(text, at, end) {
                continue;
            }
            let found = member(text, end).map_or_else(
                || pattern_end(text, at).map(|close| pattern_names(text, &skeleton, close)),
                |found| Some(vec![found]),
            );
            for (name, offset) in found.unwrap_or_default() {
                if in_worker {
                    worker_name(text, (name, offset), hits, source);
                } else if is_upper_name(name) {
                    // In lower case it can be another variable with the same name.
                    hits.push(Hit::new(name, offset, Server));
                }
            }
        }
    }

    if is_passed_on || text.contains("validationSchema") {
        schema(text, &skeleton, hits);
    }
    apply(Group::JsCall, text, hits);
    if text.contains("ConfigService") {
        nest(text, hits);
    }
    if has_dynamic_read {
        source.helpers = helpers(text, &skeleton);
    }
    helper_calls(text, &source.helpers, hits);
    // They stand in `interface Env` or `type Bindings`.
    if text.contains("Env") || text.contains("Bindings") {
        source.bindings.extend(names(Group::WorkerBinding, text));
    }
    sveltekit(text, hits);
    if text.contains("createEnv") {
        t3_env(text, &skeleton, hits);
    }
}

/// The variable behind an env object that ends at `at`: `.NAME`, `?.NAME` or `["NAME"]`, with its
/// offset.
fn member(text: &str, at: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let is = |at: usize, byte: u8| bytes.get(at) == Some(&byte);
    let skip_space = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    // `(process.env as Env).NAME`
    let cast = patterns(Group::JsCast).find_map(|cast| cast.regex.find(&text[at..]));
    let mut at = at + cast.map_or(0, |cast| cast.end());
    // TypeScript's `process.env!.NAME`
    at += usize::from(is(at, b'!'));

    let after = skip_space(at);
    let is_optional = is(after, b'?') && is(after + 1, b'.');
    if is_optional || is(after, b'.') {
        at = skip_space(after + 1 + usize::from(is_optional));
    } else if !is(at, b'[') {
        return None;
    }
    let quote = is(at, b'[').then(|| skip_space(at + 1));
    let start = quote.map_or(at, |quote| quote + 1);
    let length = name_length(text.get(start..)?);
    let end = start + length;
    let is_closed = match quote {
        Some(quote) => {
            let mark = *bytes.get(quote)?;
            matches!(mark, b'"' | b'\'' | b'`') && is(end, mark) && is(skip_space(end + 1), b']')
        }
        // `process.env.hasOwnProperty("NAME")`
        None => !is(end, b'('),
    };
    (length > 0 && is_closed).then(|| (&text[start..end], start))
}

/// Whether `text[start..end]` is the key of `define: { "process.env.NAME": ... }`. The build tool
/// puts what is behind it into the code, so this is no read.
fn is_replaced(text: &str, start: usize, end: usize) -> bool {
    let quote = text[..start].chars().next_back();
    let quote = quote.filter(|c| matches!(c, '"' | '\'' | '`'));
    let after = quote.and_then(|quote| text[end..].strip_prefix(quote));
    after.is_some_and(|after| after.trim_start_matches([' ', ']']).starts_with(':'))
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Length of the name at the start of `text`.
fn name_length(text: &str) -> usize {
    text.bytes().take_while(|byte| is_word(*byte)).count()
}

/// Whether `text[at..end]` is a variable of its own, not part of a name or a property.
fn is_whole_name(text: &str, at: usize, end: usize) -> bool {
    let is_part = |byte: &u8| is_word(*byte) || *byte == b'$';
    let bytes = text.as_bytes();
    let before = at.checked_sub(1).and_then(|at| bytes.get(at));
    !before.is_some_and(|byte| is_part(byte) || *byte == b'.')
        && !bytes.get(end).is_some_and(is_part)
}

/// The text shortly before `at`.
fn before(text: &str, at: usize) -> &str {
    let mut from = at.saturating_sub(LOOK_BACK);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    &text[from..at]
}

/// The closing bracket of the pattern that the object at `at` is assigned to:
/// `const { A, B } = process.env`.
fn pattern_end(text: &str, at: usize) -> Option<usize> {
    let before = before(text, at);
    let found = patterns(Group::JsPattern).find_map(|compiled| compiled.regex.find(before))?;
    Some(at - before.len() + found.start())
}

fn pattern_names<'a>(text: &'a str, skeleton: &str, close: usize) -> Vec<(&'a str, usize)> {
    matching_open(skeleton, close)
        .map(|open| top_level_keys(text, skeleton, open, close))
        .unwrap_or_default()
}

/// Names of parameters and imports that hold the env: `(env: NodeJS.ProcessEnv)`,
/// `import { env } from "node:process"`, `const { env } = process`.
fn named_objects(text: &str) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    let has = |word: &str| text.contains(word);
    // These patterns start with any name, so they are slow.
    let has_type = has("ProcessEnv") || has("typeof");
    for (group, is_possible) in [
        (Group::JsType, has_type),
        (Group::JsLoadEnv, has("loadEnv")),
    ] {
        for compiled in patterns(group).filter(|_| is_possible) {
            let found = compiled.regex.captures_iter(text);
            names.extend(found.filter_map(|found| Some(found.get(1)?.as_str())));
        }
    }
    // `from "process"`, and `= process` at the end of a line
    let has_import = text.match_indices("process").any(|(at, word)| {
        let after = &text[at + word.len()..];
        after.is_empty() || after.starts_with(['"', '\'', ';', ' ', '\n', '\r'])
    });
    let import = has_import.then(|| first_capture(Group::JsImport, text));
    if let Some((imported, _)) = import.flatten() {
        for item in imported.split(',') {
            let words = item.split(|c: char| c == ':' || c.is_whitespace());
            let mut words = words.filter(|word| !word.is_empty());
            if words.next() == Some("env") {
                names.insert(words.next_back().unwrap_or("env"));
            }
        }
    }
    names
}

/// A name in the env of a Worker. It counts unless something says that it is a binding, and how
/// the code goes on can say so: `env.DB.prepare(...)`.
fn worker_name(
    text: &str,
    (name, offset): (&str, usize),
    hits: &mut Vec<Hit>,
    source: &mut Source,
) {
    if !is_upper_name(name) {
        return;
    }
    let after = text[offset + name.len()..].trim_start();
    let member = after.trim_start_matches(['!', '?']).strip_prefix('.');
    let member = member.map(str::trim_start);
    let is_text = |member: &str| TEXT_MEMBERS.contains(&&member[..name_length(member)]);
    if member.is_none_or(is_text) {
        let condition = Some(Condition::NotBinding);
        let hit = Hit::new(name, offset, Server);
        hits.push(Hit { condition, ..hit });
    } else {
        source.bindings.push(name.to_owned());
    }
}

/// Reads through NestJS: `constructor(private config: ConfigService)`, then
/// `this.config.get("API_KEY")`.
fn nest(text: &str, hits: &mut Vec<Hit>) {
    let services = names(Group::NestObject, text);
    for compiled in patterns(Group::NestCall) {
        for call in compiled.regex.captures_iter(text) {
            let (Some(object), Some(name)) = (call.get(1), call.get(2)) else {
                continue;
            };
            if services.iter().any(|service| service == object.as_str()) {
                hits.push(Hit::new(name.as_str(), name.start(), compiled.context));
            }
        }
    }
}

/// Functions that read the variable whose name they get first, such as
/// `const requireEnv = (name: string) => process.env[name] ?? fail(name)`, also when they ask
/// another one of these in the same file.
fn helpers(text: &str, skeleton: &str) -> Vec<String> {
    let mut functions = Vec::new();
    for compiled in patterns(Group::JsFunction) {
        for found in compiled.regex.captures_iter(text) {
            let (Some(function), Some(parameter)) = (found.get(1), found.get(2)) else {
                continue;
            };
            if let Some(body) = body(skeleton, &parameter.range()) {
                functions.push((function.as_str(), parameter.as_str(), body));
            }
        }
    }
    // Places where a name is used that only the caller knows.
    let mut reads: Vec<(usize, &str)> = Vec::new();
    for compiled in patterns(Group::JsDynamic) {
        for found in compiled.regex.captures_iter(text) {
            let (Some(all), Some(name)) = (found.get(0), found.get(1)) else {
                continue;
            };
            // `process.env[name] = value` and `delete process.env[name]`
            let after = text[all.end()..].trim_start();
            let is_set = after.starts_with('=') && !after.starts_with("==");
            if !is_set && !text[..all.start()].trim_end().ends_with("delete") {
                reads.push((name.start(), name.as_str()));
            }
        }
    }
    let mut helpers: Vec<&str> = Vec::new();
    while let Some((at, name)) = reads.pop() {
        for (function, parameter, body) in &functions {
            let is_reader = *parameter == name && body.contains(&at);
            if is_reader && !helpers.contains(function) {
                helpers.push(function);
                reads.extend(calls_with_a_variable(text, function));
            }
        }
    }
    helpers.into_iter().map(str::to_owned).collect()
}

/// Where the code of a function is, from the place of its first parameter.
fn body(skeleton: &str, parameter: &Range<usize>) -> Option<Range<usize>> {
    let before = skeleton[..parameter.start].trim_end();
    let from = if before.ends_with('(') {
        matching_close(skeleton, before.len() - 1)? + 1
    } else {
        parameter.end
    };
    let brace = skeleton[from..].find('{');
    let arrow = skeleton[from..].find("=>");
    let Some(arrow) = arrow.filter(|arrow| brace.is_none_or(|brace| *arrow < brace)) else {
        let open = from + brace?;
        return Some(open..matching_close(skeleton, open)?);
    };
    let code = skeleton[from + arrow + "=>".len()..].trim_start();
    let open = skeleton.len() - code.len();
    if code.starts_with('{') {
        return Some(open..matching_close(skeleton, open)?);
    }
    // Without braces it is one expression.
    let ends = [";", "\n\n", "\nconst ", "\nexport ", "\nfunction "].iter();
    let end = ends.filter_map(|end| code.find(end)).min();
    Some(open..open + end.unwrap_or(code.len()))
}

/// Calls of `function` whose first argument is a variable: `(offset, variable)`.
fn calls_with_a_variable<'a>(text: &'a str, function: &str) -> Vec<(usize, &'a str)> {
    let places = text.match_indices(function).filter_map(|(at, _)| {
        let end = at + function.len();
        let arguments = text[end..].strip_prefix('(')?.trim_start();
        let variable = &arguments[..name_length(arguments)];
        let after = arguments[variable.len()..].trim_start();
        let is_call = is_whole_name(text, at, end) && after.starts_with([',', ')']);
        (is_call && !variable.is_empty()).then_some((at, variable))
    });
    places.collect()
}

/// Calls such as `requireEnv("API_KEY")` of functions that are from this file or imported. They
/// are reads when the function is one of the [`helpers`] of the project.
fn helper_calls(text: &str, own: &[String], hits: &mut Vec<Hit>) {
    let imports = LazyCell::new(|| imports(text));
    for (open, _) in text.match_indices('(') {
        let Some((function, name, offset)) = call_with_name(text, open) else {
            continue;
        };
        let is_own = own.iter().any(|it| it == function);
        let real_name = if is_own {
            Some(function)
        } else {
            imports.get(function).copied()
        };
        if let Some(function) = real_name {
            let condition = Some(Condition::Helper(function.to_owned()));
            let hit = Hit::new(name, offset, Server);
            hits.push(Hit { condition, ..hit });
        }
    }
}

/// The function, the name and the place of the name when the `(` at `open` starts a call such as
/// `requireEnv("API_KEY"` or `read<string>('PORT'`. Not for a method. No pattern does this,
/// because it would look at every word of every file.
fn call_with_name(text: &str, open: usize) -> Option<(&str, &str, usize)> {
    let is_quote = |text: &str| text.starts_with(['"', '\'', '`']);
    let inside = text[open + 1..].trim_start();
    if !is_quote(inside) {
        return None;
    }
    let start = text.len() - inside.len() + 1;
    let end = start + name_length(&text[start..]);
    let name = &text[start..end];
    let is_known = name.starts_with(|c: char| c.is_ascii_uppercase()) && is_upper_name(name);
    if !is_known || !is_quote(&text[end..]) {
        return None;
    }
    let before = without_generics(text[..open].trim_end())?;
    let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$');
    let rest = before.trim_end_matches(is_part);
    let function = &before[rest.len()..];
    let is_function = function.starts_with(|c: char| !c.is_ascii_digit());
    (is_function && !rest.ends_with('.')).then_some((function, name, start))
}

/// `read` of `read<Map<string, A>>`. `None` when the `>` at the end closes nothing.
fn without_generics(text: &str) -> Option<&str> {
    if !text.ends_with('>') {
        return Some(text);
    }
    let mut depth = 0_usize;
    for (at, byte) in text.bytes().enumerate().rev().take(LOOK_BACK) {
        match byte {
            b'>' => depth += 1,
            b'<' => depth -= 1,
            b'(' | b')' => return None,
            _ => {}
        }
        if depth == 0 {
            return Some(text[..at].trim_end());
        }
    }
    None
}

/// What a file imports: names in it, with the names in the other file.
fn imports(text: &str) -> HashMap<&str, &str> {
    let mut names = HashMap::new();
    for compiled in patterns(Group::JsImports) {
        for found in compiled.regex.captures_iter(text) {
            let clause = found.get(1).map_or("", |clause| clause.as_str());
            for item in clause.split(['{', '}', ',']) {
                let words = item.split(|c: char| c == ':' || c.is_whitespace());
                let mut words = words.filter(|word| !word.is_empty());
                if let Some(name) = words.next() {
                    names.insert(words.next_back().unwrap_or(name), name);
                }
            }
        }
    }
    names
}

/// Upper-case keys of the object schemas in a file that checks the whole env with one, for
/// example `z.object({ API_KEY: z.string() }).parse(process.env)` or envalid's `cleanEnv`.
fn schema(text: &str, skeleton: &str, hits: &mut Vec<Hit>) {
    for compiled in patterns(Group::JsSchema) {
        for found in compiled.regex.find_iter(text) {
            let open = found.end() - 1;
            let Some(close) = matching_close(skeleton, open) else {
                continue;
            };
            let names = top_level_keys(text, skeleton, open, close).into_iter();
            let names = names.filter(|(name, _)| is_upper_name(name));
            hits.extend(names.map(|(name, offset)| Hit::new(name, offset, Server)));
        }
    }
}

/// SvelteKit `$env/static/*` imports and `$env/dynamic/*` reads.
fn sveltekit(text: &str, hits: &mut Vec<Hit>) {
    if !text.contains("$env/") {
        return;
    }
    for compiled in patterns(Group::SvelteStatic) {
        for captures in compiled.regex.captures_iter(text) {
            let (Some(body), Some(kind)) = (captures.get(1), captures.get(2)) else {
                continue;
            };
            let context = if kind.as_str() == "private" {
                Server
            } else {
                Client
            };
            let mut offset = body.start();
            for item in body.as_str().split(',') {
                let name = item.split_whitespace().next().unwrap_or_default();
                let leading = item.len() - item.trim_start().len();
                hits.push(Hit::new(name, offset + leading, context));
                offset += item.len() + 1;
            }
        }
    }
    let context = if text.contains("$env/dynamic/private") {
        Server
    } else if text.contains("$env/dynamic/public") {
        Client
    } else {
        return;
    };
    let mut dynamic = Vec::new();
    apply(Group::SvelteDynamic, text, &mut dynamic);
    hits.extend(dynamic.into_iter().map(|hit| Hit { context, ..hit }));
}

/// Keys of t3-env's `createEnv({ server, client, shared })`. The reads in `runtimeEnv` that only
/// repeat those keys are dropped; other names in there, such as fallbacks, stay.
fn t3_env(text: &str, skeleton: &str, hits: &mut Vec<Hit>) {
    let mut declared = Vec::new();
    let mut runtime_blocks = Vec::new();
    for compiled in patterns(Group::CreateEnv) {
        for call in compiled.regex.find_iter(text) {
            let Some(at) = skeleton[call.end()..].find('{') else {
                continue;
            };
            let open = call.end() + at;
            let Some(close) = matching_close(skeleton, open) else {
                continue;
            };
            for (section, offset) in top_level_keys(text, skeleton, open, close) {
                let after_key = offset + section.len();
                let Some(at) = skeleton[after_key..close].find('{') else {
                    continue;
                };
                let block_open = after_key + at;
                if skeleton[after_key..block_open].trim() != ":" {
                    continue;
                }
                let Some(block_close) = matching_close(skeleton, block_open) else {
                    continue;
                };
                let context = match section {
                    "server" => Server,
                    "client" | "shared" => Client,
                    "runtimeEnv" | "runtimeEnvStrict" | "experimental__runtimeEnv" => {
                        runtime_blocks.push(block_open..block_close);
                        continue;
                    }
                    _ => continue,
                };
                for (name, offset) in top_level_keys(text, skeleton, block_open, block_close) {
                    declared.push(Hit::new(name, offset, context));
                }
            }
        }
    }
    let names: HashSet<&str> = declared.iter().map(|hit| hit.name.as_str()).collect();
    hits.retain(|hit| {
        let mut blocks = runtime_blocks.iter();
        !(names.contains(hit.name.as_str()) && blocks.any(|block| block.contains(&hit.offset)))
    });
    hits.extend(declared);
}

/// Index of the bracket that closes the one at `open`. `skeleton` comes from [`blank_literals`].
fn matching_close(skeleton: &str, open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, byte) in skeleton.bytes().enumerate().skip(open) {
        match byte {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Index of the bracket that opens the one at `close`.
fn matching_open(skeleton: &str, close: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let bytes = &skeleton.as_bytes()[..=close];
    for (index, byte) in bytes.iter().enumerate().rev() {
        match byte {
            b'}' | b')' | b']' => depth += 1,
            b'{' | b'(' | b'[' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Keys of the object literal or pattern between `open` and `close`, with their offsets.
fn top_level_keys<'a>(
    text: &'a str,
    skeleton: &str,
    open: usize,
    close: usize,
) -> Vec<(&'a str, usize)> {
    let bytes = skeleton.as_bytes();
    let mut keys = Vec::new();
    let mut depth = 0_usize;
    let mut expect_key = true;
    let mut index = open + 1;
    while index < close {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if depth == 0 && expect_key {
            expect_key = false;
            if let Some((name, start, end)) = object_key(text, skeleton, index) {
                keys.push((name, start));
                index = end;
                continue;
            }
        }
        match byte {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => expect_key = true,
            _ => {}
        }
        index += 1;
    }
    keys
}

/// The object key at `start`: `(name, name offset, end of the key)`.
fn object_key<'a>(text: &'a str, skeleton: &str, start: usize) -> Option<(&'a str, usize, usize)> {
    let (name_start, name_end, end) = if let quote @ (b'"' | b'\'') = skeleton.as_bytes()[start] {
        let close = start + 1 + skeleton[start + 1..].find(char::from(quote))?;
        (start + 1, close, close + 1)
    } else {
        let length = name_length(&skeleton[start..]);
        (start, start + length, start + length)
    };
    let rest = skeleton[end..].trim_start();
    let follows = rest.starts_with([':', ',', '}', '=']) || rest.is_empty();
    (name_end > name_start && follows).then(|| (&text[name_start..name_end], name_start, end))
}

/// Keys of every object whose `{` ends a match of the patterns of `group`, with their offsets.
pub(super) fn object_names(
    text: &str,
    syntax: Syntax,
    group: Group,
) -> Vec<(&str, usize, UsageContext)> {
    let mut names = Vec::new();
    let skeleton = LazyCell::new(|| blank_literals(text, syntax));
    for compiled in patterns(group) {
        for found in compiled.regex.find_iter(text) {
            let open = found.end() - 1;
            let close = matching_close(&skeleton, open);
            let keys = close.map(|close| top_level_keys(text, &skeleton, open, close));
            let keys = keys.unwrap_or_default().into_iter();
            names.extend(keys.map(|(name, offset)| (name, offset, compiled.context)));
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<String> {
        let mut hits = Vec::new();
        javascript(text, &mut hits, &mut Source::default());
        hits.sort_by_key(|hit| hit.offset);
        let mut names: Vec<String> = hits.into_iter().map(|hit| hit.name).collect();
        names.dedup();
        names
    }

    #[test]
    fn finds_members() {
        let cases = [
            ("process.env.A", "A"),
            ("process.env?.A", "A"),
            ("process?.env?.['A']", "A"),
            ("process.env\n  .A", "A"),
            ("process.env!.A", "A"),
            ("process.env[ `A` ]", "A"),
            ("(process.env as Record<string, string>).A", "A"),
            ("(process.env as any)[\"A\"]", "A"),
            ("globalThis.process.env.A.split(',')", "A"),
            ("if ('A' in process.env) {}", "A"),
            ("Bun.env.A", "A"),
            ("Deno.env.get('A')", "A"),
            ("this.configService.getOrThrow<string>(\"A_B\")", "A_B"),
            ("app.get(ConfigService).get('A_B')", "A_B"),
            (
                "constructor(private readonly config: ConfigService<Env, true>) {}\n\
                 key = this.config.get<string>('A_B', { infer: true })",
                "A_B",
            ),
            (
                "const settings = app.get<ConfigService>(ConfigService);\n\
                 settings.getOrThrow('A_B')",
                "A_B",
            ),
        ];
        for (text, name) in cases {
            assert_eq!(names(text), [name], "{text}");
        }
        let nothing = [
            "process.env[key]",
            "process.env[`A_${key}`]",
            "process.env.hasOwnProperty(key)",
            "preprocess.env.A",
            "process.environment.A",
            "configService.get('database.url')",
            "class A { constructor(config: ConfigService, cache: Cache) {} }\ncache.get('A_B')",
            "const x = process.env !== undefined",
        ];
        for text in nothing {
            assert_eq!(names(text), [] as [&str; 0], "{text}");
        }
    }

    #[test]
    fn keys_that_the_build_replaces_are_no_reads() {
        let text = "const env = loadEnv(mode, process.cwd(), '');\n\
                    export default { define: {\n\
                    'process.env.A': JSON.stringify(env.B),\n\
                    \"import.meta.env.C\": `\"${process.env.D}\"`,\n\
                    [`process.env.E`]: 'x',\n\
                    F: on ? process.env.G : process.env['H'],\n} }";
        assert_eq!(names(text), ["B", "D", "G", "H"]);
    }

    #[test]
    fn follows_the_object_into_variables() {
        let cases = [
            (
                "const env = process.env;\nenv.A; env?.['B']; env.lower",
                "A B",
            ),
            ("const env: Env = opts.env ?? process.env\nenv.A", "A"),
            ("function f(env = process.env) { return env.A }", "A"),
            (
                "function f({ env = process.env } = {}) { return env.A }",
                "A",
            ),
            ("const f = (env: NodeJS.ProcessEnv) => env.A", "A"),
            ("import { env as all } from 'node:process'\nall.A", "A"),
            ("const { env } = process;\nenv.A", "A"),
            (
                "const env: Env = await loadEnv(mode, folder);\nenv.A",
                "A",
            ),
            ("const env = process.env\nconst { A, B: b } = env", "A B"),
            ("const env = process.env\nthis.env.A; myenv.B; env_x.C", ""),
        ];
        for (text, expected) in cases {
            let expected: Vec<&str> = expected.split_whitespace().collect();
            assert_eq!(names(text), expected, "{text}");
        }
    }

    #[test]
    fn reads_patterns() {
        let text = "const { A, 'B': b, C = \"}\", D: { x } = {}, ...rest }: Env = process.env";
        assert_eq!(names(text), ["A", "B", "C", "D"]);
        assert_eq!(names("({ A } = process.env)"), ["A"]);
        // The pattern takes what the function returns, not the env.
        let text = "const { city } = process.env.VERCEL === '1' ? geo(req) : LOCAL;";
        assert_eq!(names(text), ["VERCEL"]);
    }

    #[test]
    fn reads_schemas_of_the_whole_env() {
        let text = r#"
const Schema = z.object({
  A: z.string().regex(/^[{"]/),
  "B": z.enum(["x", "y"]).default("x"),
  nested: z.object({ lower: z.string() }),
}).extend({ C: z.string() });
const source = { ...clean(process.env) };
export const env = Schema.parse(source);
"#;
        assert_eq!(names(text), ["A", "B", "C"]);
        assert_eq!(names("cleanEnv(process.env, { A: str() })"), ["A"]);
        let nest = "ConfigModule.forRoot({ validationSchema: Joi.object({ A: Joi.string() }) })";
        assert_eq!(names(nest), ["A"]);
        assert_eq!(
            names("z.object({ A: z.string() }).parse(body)"),
            [] as [&str; 0]
        );
    }

    #[test]
    fn template_strings_do_not_hide_later_sections() {
        let text = "createEnv({ onError: () => `${a}: ${b.join('\\n')}`,\n\
                    runtimeEnv: { A: process.env.A }, server: { A: z.string() } })";
        let mut hits = Vec::new();
        javascript(text, &mut hits, &mut Source::default());
        let offsets: Vec<usize> = hits.iter().map(|hit| hit.offset).collect();
        assert_eq!(offsets, [text.rfind("A:").unwrap()]);
    }

    #[test]
    fn keeps_fallbacks_in_runtime_env() {
        let text = "createEnv({ server: { A: z.string() }, runtimeEnv: {\n\
                    A: process.env.A ?? process.env.OLD_A,\n} })";
        assert_eq!(names(text), ["A", "OLD_A"]);
    }

    #[test]
    fn matches_brackets() {
        let text = "f({ a: '}', b: [1, 2] })";
        let skeleton = blank_literals(text, Syntax::Slashes);
        assert_eq!(matching_close(&skeleton, 1), Some(text.len() - 1));
        assert_eq!(matching_open(&skeleton, text.len() - 1), Some(1));
        let keys = top_level_keys(text, &skeleton, 2, text.len() - 2);
        assert_eq!(keys, [("a", 4), ("b", 12)]);
        assert_eq!(matching_close("(", 0), None);
        assert_eq!(matching_open("a}", 1), None);
    }
}
