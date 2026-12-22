//! Hook files embedded in the binary, and the environment that loads them into a child.
//!
//! The Node.js hook goes into `NODE_OPTIONS` (`--import <file URL>?<trace file>,<root>`), the
//! Python hook into `PYTHONPATH` (as `sitecustomize.py`) and, on Linux, the native shim into
//! `LD_PRELOAD`.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use envsift_core::trace::{TRACE_FILE_ENV, TRACE_ROOT_ENV};

/// The Node.js hook (`packages/trace-node/src/envsift-trace.mjs`).
pub const NODE_HOOK_SOURCE: &str =
    include_str!("../../../../../packages/trace-node/src/envsift-trace.mjs");

/// The Python hook (`packages/trace-python/sitecustomize.py`).
pub const PYTHON_HOOK_SOURCE: &str =
    include_str!("../../../../../packages/trace-python/sitecustomize.py");

/// Overrides the directory the hooks are written to.
pub const CACHE_DIR_ENV: &str = "ENVSIFT_CACHE_DIR";

/// Path of the native shim. An empty value turns native tracing off.
pub const TRACE_LIB_ENV: &str = "ENVSIFT_TRACE_LIB";

/// File names of the native shim: the released name, then the name cargo would give it.
pub const NATIVE_LIB_NAMES: [&str; 2] = ["libenvsift_trace.so", "libenvsift_trace_preload.so"];

const NODE_HOOK_FILE: &str = "envsift-trace.mjs";
const PYTHON_HOOK_FILE: &str = "sitecustomize.py";

/// Hook files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledHooks {
    /// The Node.js hook.
    pub node: PathBuf,
    /// Directory holding the Python `sitecustomize.py`.
    pub python_dir: PathBuf,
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

/// Writes the hooks to `<cache>/trace/<version>-<hash>/` unless they are already there.
pub fn install(cache_dir: &Path) -> io::Result<InstalledHooks> {
    let version = format!("{}-{:012x}", env!("CARGO_PKG_VERSION"), assets_hash());
    let dir = std::path::absolute(cache_dir.join("trace").join(version))?;
    let node = dir.join(NODE_HOOK_FILE);
    let python_dir = dir.join("py");
    write_if_changed(&node, NODE_HOOK_SOURCE)?;
    write_if_changed(&python_dir.join(PYTHON_HOOK_FILE), PYTHON_HOOK_SOURCE)?;
    Ok(InstalledHooks { node, python_dir })
}

/// 48-bit FNV-1a hash of the embedded hooks, so changed hooks get a fresh directory.
fn assets_hash() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for source in [NODE_HOOK_SOURCE, PYTHON_HOOK_SOURCE] {
        for byte in source.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash & 0xffff_ffff_ffff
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
    let flag = node_flag(&hooks.node, trace_file, root);
    let node_options = node_options(lookup("NODE_OPTIONS"), &flag);
    let python_path = python_path(lookup("PYTHONPATH"), &hooks.python_dir);
    let mut vars = vec![
        (OsString::from(TRACE_FILE_ENV), trace_file.into()),
        (OsString::from(TRACE_ROOT_ENV), root.into()),
        (OsString::from("NODE_OPTIONS"), node_options),
        (OsString::from("PYTHONPATH"), python_path),
    ];
    if let Native::Library(library) = native {
        let preload = ld_preload(lookup("LD_PRELOAD"), library);
        vars.push((OsString::from("LD_PRELOAD"), preload));
    }
    vars
}

/// `--import <hook URL>`. The query carries the paths to processes started with a filtered
/// environment: Turborepo's strict mode keeps `NODE_OPTIONS` and drops the trace variables.
/// A comma separates them because `&` would end the command for `cmd.exe` in a script that
/// expands `%NODE_OPTIONS%`.
fn node_flag(hook: &Path, trace_file: &Path, root: &Path) -> String {
    let mut flag = format!("--import {}?", file_url(hook));
    percent_encode(&trace_file.to_string_lossy(), &mut flag);
    flag.push(',');
    percent_encode(&root.to_string_lossy(), &mut flag);
    flag
}

/// Appends the hook's flag to `NODE_OPTIONS`, in place of an outer `envsift trace`'s: that
/// hook would load first and keep this one from starting.
fn node_options(existing: Option<OsString>, flag: &str) -> OsString {
    let mut value = existing.unwrap_or_default();
    let text = value.to_string_lossy().into_owned();
    let hook = format!("/{NODE_HOOK_FILE}?");
    if text.contains(&hook) {
        let mut kept: Vec<&str> = Vec::new();
        for word in text.split(' ') {
            if !word.contains(&hook) {
                kept.push(word);
            } else if kept.last() == Some(&"--import") {
                kept.pop();
            }
        }
        value = kept.join(" ").into();
    }
    if !value.is_empty() {
        value.push(" ");
    }
    value.push(flag);
    value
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

/// `file://` URL for an absolute path. Everything but unreserved characters is
/// percent-encoded, so the URL never needs quoting inside `NODE_OPTIONS`.
pub fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut url = String::from("file://");
    if !text.starts_with('/') {
        url.push('/');
    }
    percent_encode(&text, &mut url);
    url
}

/// Appends `text`, percent-encoding all but unreserved characters, `/` and `:`.
fn percent_encode(text: &str, out: &mut String) {
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    #[test]
    fn builds_file_urls() {
        let url = file_url(Path::new("/tmp/my cache/envsift-trace.mjs"));
        assert_eq!(url, "file:///tmp/my%20cache/envsift-trace.mjs");
        let url = file_url(Path::new("C:\\Users\\dev\\envsift-trace.mjs"));
        assert_eq!(url, "file:///C:/Users/dev/envsift-trace.mjs");
    }

    #[test]
    fn appends_the_node_hook_once() {
        let hook = Path::new("/cache/envsift-trace.mjs");
        let trace = Path::new("/my app/t+r.jsonl");
        let flag = node_flag(hook, trace, Path::new("/my app"));
        let expected = "--import file:///cache/envsift-trace.mjs\
                        ?/my%20app/t%2Br.jsonl,/my%20app";
        assert_eq!(flag, expected);
        assert_eq!(node_options(None, &flag), expected);
        let existing = OsString::from("--max-old-space-size=64");
        let combined = node_options(Some(existing), &flag);
        let appended = format!("--max-old-space-size=64 {flag}");
        assert_eq!(combined, appended.as_str());
        assert_eq!(node_options(Some(combined.clone()), &flag), combined);
        let inner = node_flag(hook, Path::new("/inner.jsonl"), Path::new("/my app"));
        let nested = node_options(Some(combined), &inner);
        let replaced = format!("--max-old-space-size=64 {inner}");
        assert_eq!(nested, replaced.as_str());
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
        let hooks = install(cache.path()).unwrap();
        assert_eq!(fs::read_to_string(&hooks.node).unwrap(), NODE_HOOK_SOURCE);
        let python = hooks.python_dir.join(PYTHON_HOOK_FILE);
        assert_eq!(fs::read_to_string(&python).unwrap(), PYTHON_HOOK_SOURCE);
        assert_eq!(install(cache.path()).unwrap(), hooks);
        assert!(hooks.node.is_absolute());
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
            node: PathBuf::from("/cache/envsift-trace.mjs"),
            python_dir: PathBuf::from("/cache/py"),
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
            "LD_PRELOAD",
        ];
        assert_eq!(names, expected);
        let vars = child_env(&hooks, trace, root, &Native::Disabled, &no_env);
        assert_eq!(vars.len(), 4);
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
