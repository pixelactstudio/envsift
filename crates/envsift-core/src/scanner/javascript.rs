//! Env reads in JavaScript and TypeScript, also inside Vue, Svelte and Astro files.
//!
//! Everything starts at an env object such as `process.env`. Either a name follows it, or the
//! object goes somewhere: into a pattern (`const { A } = process.env`), into a variable
//! (`const env = process.env`) or into a schema (`z.object({ A: ... }).parse(process.env)`).

use std::cell::LazyCell;
use std::collections::{BTreeSet, HashSet};

use super::UsageContext::{self, Client, Server};
use super::extract::{Group, Hit, apply, first_capture, is_upper_name, patterns};
use crate::comments::{Syntax, blank_literals};

/// Variables Vite always defines; they are not read from env files.
const VITE_BUILTINS: &[&str] = &["BASE_URL", "DEV", "MODE", "PROD", "SSR"];

/// Bytes before an env object in which the variable or pattern it is assigned to is searched.
const LOOK_BACK: usize = 300;

/// Every variable mentioned in `text`, which has no comments anymore.
pub(super) fn javascript(text: &str, hits: &mut Vec<Hit>) {
    // Only needed where brackets have to be matched.
    let skeleton = LazyCell::new(|| blank_literals(text, Syntax::Slashes));
    let mut aliases = named_objects(text);
    let mut is_passed_on = false;

    for compiled in patterns(Group::JsObject) {
        for object in compiled.regex.find_iter(text) {
            let context = compiled.context;
            let mut add = |name: &str, offset: usize| {
                if context != Client || !VITE_BUILTINS.contains(&name) {
                    hits.push(Hit::new(name, offset, context));
                }
            };
            if let Some((name, offset)) = member(text, object.end()) {
                add(name, offset);
                continue;
            }
            let before = before(text, object.start());
            if let Some((name, offset)) = first_capture(Group::JsIn, before) {
                add(name, object.start() - before.len() + offset);
            } else if let Some(close) = pattern_end(text, object.start()) {
                for (name, offset) in pattern_names(text, &skeleton, close) {
                    add(name, offset);
                }
            } else {
                is_passed_on = true;
                aliases.extend(first_capture(Group::JsAlias, before).map(|(name, _)| name));
            }
        }
    }

    for alias in aliases {
        for (at, _) in text.match_indices(alias) {
            let end = at + alias.len();
            if !is_whole_name(text, at, end) {
                continue;
            }
            let found = member(text, end).map_or_else(
                || pattern_end(text, at).map(|close| pattern_names(text, &skeleton, close)),
                |found| Some(vec![found]),
            );
            let found = found.unwrap_or_default().into_iter();
            // Another variable can have the same name, so only take what looks like an env name.
            let names = found.filter(|(name, _)| is_upper_name(name));
            hits.extend(names.map(|(name, offset)| Hit::new(name, offset, Server)));
        }
    }

    if is_passed_on || text.contains("validationSchema") {
        schema(text, &skeleton, hits);
    }
    apply(Group::JsCall, text, hits);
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
    for compiled in patterns(Group::JsType) {
        let found = compiled.regex.captures_iter(text);
        names.extend(found.filter_map(|found| Some(found.get(1)?.as_str())));
    }
    if let Some((imported, _)) = first_capture(Group::JsImport, text) {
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
        javascript(text, &mut hits);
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
            "const x = process.env !== undefined",
        ];
        for text in nothing {
            assert_eq!(names(text), [] as [&str; 0], "{text}");
        }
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
        javascript(text, &mut hits);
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
