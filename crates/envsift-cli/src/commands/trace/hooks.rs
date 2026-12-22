//! Hook files embedded in the binary, and the environment that loads them into a child.
//!
//! The Node.js hook goes into `NODE_OPTIONS` (`--require <stub>`, a small file that loads it with
//! the trace file and the root), the Python hook into `PYTHONPATH` (as `sitecustomize.py`) and,
//! on Linux, the native shim into `LD_PRELOAD`. Bun gets a preload that only notes that it ran
//! code: `Bun.env` cannot be watched. Deno records what it reads itself, see the `deno` module.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use envsift_core::trace::{TRACE_FILE_ENV, TRACE_ROOT_ENV};

/// The Node.js hook (`packages/trace-node/src/envsift-trace.cjs`).
pub const NODE_HOOK_SOURCE: &str =
    include_str!("../../../../../packages/trace-node/src/envsift-trace.cjs");

/// The Python hook (`packages/trace-python/sitecustomize.py`).
pub const PYTHON_HOOK_SOURCE: &str =
    include_str!("../../../../../packages/trace-python/sitecustomize.py");

/// Overrides the directory the hooks are written to.
pub const CACHE_DIR_ENV: &str = "ENVSIFT_CACHE_DIR";

/// Path of the native shim. An empty value turns native tracing off.
pub const TRACE_LIB_ENV: &str = "ENVSIFT_TRACE_LIB";

/// File names of the native shim: the released name, then the name cargo would give it.
pub const NATIVE_LIB_NAMES: [&str; 2] = ["libenvsift_trace.so", "libenvsift_trace_preload.so"];

const NODE_HOOK_FILE: &str = "envsift-trace.cjs";
/// Start of a stub's file name. The hook looks for it in `NODE_OPTIONS`.
const NODE_STUB_PREFIX: &str = "envsift-trace-";
const PYTHON_HOOK_FILE: &str = "sitecustomize.py";

/// Hook files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledHooks {
    /// The stub that loads the Node.js hook.
    pub node: PathBuf,
    /// Directory holding the Python `sitecustomize.py`.
    pub python_dir: PathBuf,
    /// What Bun preloads.
    pub bun: PathBuf,
}

/// Where the native shim stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Native {
    /// Preload this library.
    Library(PathBuf),
    /// Turned off with an empty `ENVSIFT_TRACE_LIB`.
    Disabled,
    /// The library was not found; the text says where envsift looked.
    Missing(String),
    /// `LD_PRELOAD` tracing only exists on Linux.
    Unsupported,
}

/// The cache directory for hook files: `ENVSIFT_CACHE_DIR`, the platform cache directory, or
/// `<state>/cache`.
pub fn cache_dir<F>(state_dir: &Path, lookup: &F) -> PathBuf
where
    F: Fn(&str) -> Option<OsString>,
{
    let custom = lookup(CACHE_DIR_ENV).filter(|dir| !dir.is_empty());
    if let Some(dir) = custom {
        return PathBuf::from(dir);
    }
    match BaseDirs::new() {
        Some(base) => base.cache_dir().join("envsift"),
        None => state_dir.join("cache"),
    }
}

/// Writes the hooks to `<cache>/trace/<version>-<hash>/` unless they are already there, and the
/// stub for a run that traces into `trace_file` in the project at `root`.
pub fn install(cache_dir: &Path, trace_file: &Path, root: &Path) -> io::Result<InstalledHooks> {
    let version = format!("{}-{:012x}", env!("CARGO_PKG_VERSION"), assets_hash());
    let dir = std::path::absolute(cache_dir.join("trace").join(version))?;
    write_if_changed(&dir.join(NODE_HOOK_FILE), NODE_HOOK_SOURCE)?;
    let script = stub_script(trace_file, root)?;
    let name = format!("{NODE_STUB_PREFIX}{:016x}.cjs", fnv([script.as_str()]));
    let node = dir.join(name);
    write_if_changed(&node, &script)?;
    let python_dir = dir.join("py");
    write_if_changed(&python_dir.join(PYTHON_HOOK_FILE), PYTHON_HOOK_SOURCE)?;
    let script = bun_script(trace_file)?;
    let bun = dir.join(format!("envsift-bun-{:016x}.cjs", fnv([script.as_str()])));
    write_if_changed(&bun, &script)?;
    Ok(InstalledHooks {
        node,
        python_dir,
        bun,
    })
}

/// The paths are in the stub, not in the environment: Turborepo's strict mode keeps
/// `NODE_OPTIONS` and drops the trace variables.
fn stub_script(trace_file: &Path, root: &Path) -> io::Result<String> {
    let trace_file = serde_json::to_string(&trace_file.to_string_lossy())?;
    let root = serde_json::to_string(&root.to_string_lossy())?;
    Ok(format!(
        "require(\"./{NODE_HOOK_FILE}\").install({trace_file}, {root}, __filename)\n"
    ))
}

/// Notes in the trace that Bun ran code, which is all that can be said about it.
fn bun_script(trace_file: &Path) -> io::Result<String> {
    let trace_file = serde_json::to_string(&trace_file.to_string_lossy())?;
    Ok(format!(
        "try {{\n  const line = {{ t: \"start\", by: \"bun\", runtime: \"bun\", pid: process.pid }}\n  \
         require(\"node:fs\").appendFileSync({trace_file}, JSON.stringify(line) + \"\\n\")\n\
         }} catch {{}}\n"
    ))
}

/// 48-bit hash of the embedded hooks, so changed hooks get a fresh directory.
fn assets_hash() -> u64 {
    fnv([NODE_HOOK_SOURCE, PYTHON_HOOK_SOURCE]) & 0xffff_ffff_ffff
}

/// FNV-1a.
fn fnv<const N: usize>(texts: [&str; N]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for text in texts {
        for byte in text.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn has_contents(path: &Path, contents: &str) -> bool {
    match fs::read(path) {
        Ok(current) => current == contents.as_bytes(),
        Err(_) => false,
    }
}

/// Writes through a temporary file and a rename, so concurrent runs never see half a file.
fn write_if_changed(path: &Path, contents: &str) -> io::Result<()> {
    if has_contents(path, contents) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&temp, contents)?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            if has_contents(path, contents) {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// Finds the native shim: `ENVSIFT_TRACE_LIB`, then next to the envsift binary.
pub fn find_native<F>(lookup: &F, exe: Option<&Path>) -> Native
where
    F: Fn(&str) -> Option<OsString>,
{
    if !cfg!(target_os = "linux") {
        return Native::Unsupported;
    }
    if let Some(custom) = lookup(TRACE_LIB_ENV) {
        if custom.is_empty() {
            return Native::Disabled;
        }
        let path = PathBuf::from(custom);
        if path.is_file() {
            return Native::Library(std::path::absolute(&path).unwrap_or(path));
        }
        let shown = path.display();
        let note = format!("{TRACE_LIB_ENV} points at {shown}, which is not a file");
        return Native::Missing(note);
    }
    if let Some(dir) = exe.and_then(Path::parent) {
        for name in NATIVE_LIB_NAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Native::Library(candidate);
            }
        }
    }
    let name = NATIVE_LIB_NAMES[0];
    let note = format!("{name} is not next to envsift; set {TRACE_LIB_ENV} to its path");
    Native::Missing(note)
}

/// Variables to set on the traced command. `root` is the project root, as an absolute path.
pub fn child_env<F>(
    hooks: &InstalledHooks,
    trace_file: &Path,
    root: &Path,
    native: &Native,
    lookup: &F,
) -> Vec<(OsString, OsString)>
where
    F: Fn(&str) -> Option<OsString>,
{
    let flag = node_flag(&hooks.node);
    let node_options = node_options(lookup("NODE_OPTIONS"), &flag);
    let python_path = python_path(lookup("PYTHONPATH"), &hooks.python_dir);
    let mut vars = vec![
        (OsString::from(TRACE_FILE_ENV), trace_file.into()),
        (OsString::from(TRACE_ROOT_ENV), root.into()),
        (OsString::from("NODE_OPTIONS"), node_options),
        (OsString::from("PYTHONPATH"), python_path),
    ];
    if let Some(options) = bun_options(lookup("BUN_OPTIONS"), &hooks.bun) {
        vars.push((OsString::from("BUN_OPTIONS"), options));
    } else if lookup("BUN_INSPECT_PRELOAD").is_none() {
        // For a path that `BUN_OPTIONS` cannot hold.
        let preload = OsString::from(&hooks.bun);
        vars.push((OsString::from("BUN_INSPECT_PRELOAD"), preload));
    }
    if let Native::Library(library) = native {
        let preload = ld_preload(lookup("LD_PRELOAD"), library);
        vars.push((OsString::from("LD_PRELOAD"), preload));
    }
    vars
}

/// `--require=<stub>`, which every Node.js version from 16 on takes in `NODE_OPTIONS`.
fn node_flag(stub: &Path) -> String {
    format!("--require={}", node_quoted(&stub.to_string_lossy()))
}

/// A path the way `NODE_OPTIONS` needs it: quoted only when it has to be, since some tools split
/// the variable themselves and do not know quotes.
fn node_quoted(path: &str) -> String {
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.replace('\\', "\\\\")
    };
    if path.contains([' ', '"', '\\']) {
        format!("\"{}\"", path.replace('"', "\\\""))
    } else {
        path
    }
}

/// Appends the hook's flag to `NODE_OPTIONS`, in place of an outer `envsift trace`'s: that
/// hook would load first and keep this one from starting.
fn node_options(existing: Option<OsString>, flag: &str) -> OsString {
    let mut value = existing.unwrap_or_default();
    let text = value.to_string_lossy().into_owned();
    if text.contains(NODE_STUB_PREFIX) {
        let kept: Vec<&str> = option_words(&text)
            .into_iter()
            .filter(|word| !loads_a_stub(word))
            .collect();
        value = kept.join(" ").into();
    }
    if !value.is_empty() {
        value.push(" ");
    }
    value.push(flag);
    value
}

/// Whether an option loads a stub: `--require=` as written here, or `--import=` as the hook
/// writes it for Next.js, of an `envsift-trace-<16 hex digits>.cjs`.
fn loads_a_stub(word: &str) -> bool {
    let flag = word.starts_with("--require=") || word.starts_with("--import=");
    let name = word.trim_end_matches('"').strip_suffix(".cjs");
    let hash = name.and_then(|name| name.rsplit_once(NODE_STUB_PREFIX));
    flag && hash.is_some_and(|(_, hash)| {
        hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// `NODE_OPTIONS` split on spaces outside quotes, as Node.js reads it.
fn option_words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (index, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                words.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    words.push(&text[start..]);
    words
}

/// Appends the preload to `BUN_OPTIONS`, unless its path has what Bun cannot read there: it
/// knows no quotes.
fn bun_options(existing: Option<OsString>, preload: &Path) -> Option<OsString> {
    let preload = preload.to_str()?;
    if preload.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')) {
        return None;
    }
    let mut value = existing.unwrap_or_default();
    if !value.is_empty() {
        value.push(" ");
    }
    value.push(format!("--preload={preload}"));
    Some(value)
}

/// Puts the Python hook directory first on `PYTHONPATH`.
fn python_path(existing: Option<OsString>, dir: &Path) -> OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(value) = existing.filter(|value| !value.is_empty()) {
        paths.extend(std::env::split_paths(&value));
    }
    match std::env::join_paths(paths) {
        Ok(joined) => joined,
        Err(_) => dir.as_os_str().to_owned(),
    }
}

/// Puts the native shim first in `LD_PRELOAD`.
fn ld_preload(existing: Option<OsString>, library: &Path) -> OsString {
    let mut value = library.as_os_str().to_owned();
    if let Some(rest) = existing.filter(|rest| !rest.is_empty()) {
        value.push(":");
        value.push(rest);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    #[test]
    fn quotes_paths_only_when_needed() {
        assert_eq!(
            node_quoted("/c/envsift-trace-1.cjs"),
            "/c/envsift-trace-1.cjs"
        );
        assert_eq!(node_quoted("/a b/x.cjs"), "\"/a b/x.cjs\"");
        assert_eq!(node_quoted("/a\"b/x.cjs"), "\"/a\\\"b/x.cjs\"");
        let windows = node_quoted("C:\\x");
        let expected = if cfg!(windows) { "C:/x" } else { "\"C:\\\\x\"" };
        assert_eq!(windows, expected);
    }

    #[test]
    fn appends_the_node_hook_once() {
        let stub = Path::new("/my cache/envsift-trace-0a1b0a1b0a1b0a1b.cjs");
        let flag = node_flag(stub);
        assert_eq!(
            flag,
            "--require=\"/my cache/envsift-trace-0a1b0a1b0a1b0a1b.cjs\""
        );
        assert_eq!(node_options(None, &flag), flag.as_str());
        let existing = OsString::from("--max-old-space-size=64");
        let combined = node_options(Some(existing), &flag);
        let appended = format!("--max-old-space-size=64 {flag}");
        assert_eq!(combined, appended.as_str());
        assert_eq!(node_options(Some(combined.clone()), &flag), combined);
        // An outer trace's hook goes, however it was loaded; other options stay.
        let stale = "/a/envsift-trace-ffffffffffffffff.cjs";
        let kept = "--require=\"/x y/dd.cjs\" --require /p/envsift-trace-demo/a.js";
        let outer = format!("--require={stale} --import=file://{stale} {kept}");
        let inner = node_flag(Path::new("/b/envsift-trace-eeeeeeeeeeeeeeee.cjs"));
        let nested = node_options(Some(OsString::from(outer)), &inner);
        assert_eq!(nested, format!("{kept} {inner}").as_str());
    }

    #[test]
    fn puts_the_python_hook_first() {
        let dir = std::env::temp_dir().join("hooks");
        let other = std::env::temp_dir().join("other");
        let existing = std::env::join_paths([&other]).unwrap();
        let joined = python_path(Some(existing), &dir);
        let paths: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(paths, [dir.clone(), other]);
        assert_eq!(python_path(None, &dir), dir.clone().into_os_string());
    }

    #[test]
    fn prepends_the_native_shim() {
        let library = Path::new("/opt/libenvsift_trace.so");
        let value = ld_preload(Some(OsString::from("/usr/lib/other.so")), library);
        assert_eq!(value, "/opt/libenvsift_trace.so:/usr/lib/other.so");
        assert_eq!(ld_preload(None, library), library.as_os_str().to_owned());
    }

    #[test]
    fn installs_hooks_once() {
        let cache = tempfile::tempdir().unwrap();
        let (trace, root) = (Path::new("/p/a \"t\".jsonl"), Path::new("/p"));
        let hooks = install(cache.path(), trace, root).unwrap();
        let hook = hooks.node.with_file_name(NODE_HOOK_FILE);
        assert_eq!(fs::read_to_string(hook).unwrap(), NODE_HOOK_SOURCE);
        let stub = fs::read_to_string(&hooks.node).unwrap();
        let call = concat!(
            "require(\"./envsift-trace.cjs\").install(",
            "\"/p/a \\\"t\\\".jsonl\", \"/p\", __filename)\n"
        );
        assert_eq!(stub, call);
        let python = hooks.python_dir.join(PYTHON_HOOK_FILE);
        assert_eq!(fs::read_to_string(&python).unwrap(), PYTHON_HOOK_SOURCE);
        let bun = fs::read_to_string(&hooks.bun).unwrap();
        assert!(
            bun.contains("appendFileSync(\"/p/a \\\"t\\\".jsonl\","),
            "{bun}"
        );
        assert_eq!(install(cache.path(), trace, root).unwrap(), hooks);
        assert!(hooks.node.is_absolute());
        // Another run gets its own stub.
        let other = install(cache.path(), Path::new("/p/b.jsonl"), root).unwrap();
        assert_ne!(other.node, hooks.node);
    }

    #[test]
    fn uses_the_cache_override() {
        let lookup = |name: &str| (name == CACHE_DIR_ENV).then(|| OsString::from("/x/cache"));
        let state = Path::new("/state");
        assert_eq!(cache_dir(state, &lookup), PathBuf::from("/x/cache"));
        assert_ne!(cache_dir(state, &no_env), PathBuf::from("/x/cache"));
    }

    #[test]
    fn builds_the_child_env() {
        let hooks = InstalledHooks {
            node: PathBuf::from("/cache/envsift-trace-0.cjs"),
            python_dir: PathBuf::from("/cache/py"),
            bun: PathBuf::from("/cache/envsift-bun-0.cjs"),
        };
        let native = Native::Library(PathBuf::from("/opt/libenvsift_trace.so"));
        let trace = Path::new("/p/trace.jsonl");
        let root = Path::new("/p");
        let vars = child_env(&hooks, trace, root, &native, &no_env);
        let names: Vec<_> = vars.iter().map(|(n, _)| n.to_string_lossy()).collect();
        let expected = [
            "ENVSIFT_TRACE_FILE",
            "ENVSIFT_TRACE_ROOT",
            "NODE_OPTIONS",
            "PYTHONPATH",
            "BUN_OPTIONS",
            "LD_PRELOAD",
        ];
        assert_eq!(names, expected);
        let vars = child_env(&hooks, trace, root, &Native::Disabled, &no_env);
        assert_eq!(vars.len(), 5);
    }

    #[test]
    fn tells_bun_where_the_preload_is() {
        let preload = Path::new("/c/envsift-bun-1.cjs");
        let joined = bun_options(Some(OsString::from("--smol")), preload).unwrap();
        assert_eq!(joined, "--smol --preload=/c/envsift-bun-1.cjs");
        assert_eq!(bun_options(None, Path::new("/my cache/b.cjs")), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_the_native_shim() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join(NATIVE_LIB_NAMES[0]);
        fs::write(&library, b"").unwrap();
        let exe = dir.path().join("envsift");
        let found = find_native(&no_env, Some(&exe));
        assert_eq!(found, Native::Library(library.clone()));

        let disabled = |name: &str| (name == TRACE_LIB_ENV).then(OsString::new);
        assert_eq!(find_native(&disabled, Some(&exe)), Native::Disabled);

        let missing = |name: &str| (name == TRACE_LIB_ENV).then(|| OsString::from("/nope.so"));
        assert!(matches!(find_native(&missing, None), Native::Missing(_)));
        assert!(matches!(find_native(&no_env, None), Native::Missing(_)));

        let custom = library.clone().into_os_string();
        let custom = move |name: &str| (name == TRACE_LIB_ENV).then(|| custom.clone());
        assert_eq!(find_native(&custom, None), Native::Library(library));
    }
}
