//! The interposed libc functions. Every `unsafe` block states why it is sound.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::line;
use crate::seen::Seen;

type GetenvFn = unsafe extern "C" fn(*const c_char) -> *mut c_char;

const TRACE_FILE_ENV: &CStr = c"ENVSIFT_TRACE_FILE";
const PROGRAM_CAPACITY: usize = 64;
const UNKNOWN_PROGRAM: &[u8] = b"unknown";

static REAL_GETENV: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_SECURE_GETENV: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static SINK: OnceLock<Option<Sink>> = OnceLock::new();
static SEEN: Seen = Seen::new();

thread_local! {
    /// Set while this thread runs the hook, so lookups made by the hook itself are not traced.
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// Interposed `getenv(3)`: returns what libc returns and records the name.
///
/// # Safety
///
/// Same contract as libc's `getenv`: `name` must be a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getenv(name: *const c_char) -> *mut c_char {
    let Some(real) = next_symbol(&REAL_GETENV, c"getenv") else {
        return std::ptr::null_mut();
    };
    // SAFETY: forwards the caller's argument to libc's `getenv` unchanged.
    let value = unsafe { real(name) };
    // SAFETY: the caller guarantees `name` is a NUL-terminated string.
    unsafe { record(name) };
    value
}

/// Interposed `secure_getenv(3)`: returns what libc returns and records the name.
///
/// # Safety
///
/// Same contract as libc's `secure_getenv`: `name` must be a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn secure_getenv(name: *const c_char) -> *mut c_char {
    let Some(real) = next_symbol(&REAL_SECURE_GETENV, c"secure_getenv") else {
        return std::ptr::null_mut();
    };
    // SAFETY: forwards the caller's argument to libc's `secure_getenv` unchanged.
    let value = unsafe { real(name) };
    // SAFETY: the caller guarantees `name` is a NUL-terminated string.
    unsafe { record(name) };
    value
}

/// The next definition of `symbol` after this library (libc's), looked up once.
fn next_symbol(cache: &AtomicPtr<c_void>, symbol: &CStr) -> Option<GetenvFn> {
    let mut address = cache.load(Ordering::Acquire);
    if address.is_null() {
        // SAFETY: `dlsym` is thread safe, `RTLD_NEXT` is a valid pseudo handle and `symbol` is
        // a NUL-terminated string.
        address = unsafe { libc::dlsym(libc::RTLD_NEXT, symbol.as_ptr()) };
        if address.is_null() {
            return None;
        }
        cache.store(address, Ordering::Release);
    }
    // SAFETY: `address` is libc's `getenv` or `secure_getenv`; both have this C signature.
    Some(unsafe { std::mem::transmute::<*mut c_void, GetenvFn>(address) })
}

/// Appends a `read` event for `name`, unless this thread is already inside the hook.
///
/// # Safety
///
/// `name` must be null or a NUL-terminated string that stays valid during the call.
unsafe fn record(name: *const c_char) {
    if name.is_null() || !enter() {
        return;
    }
    // SAFETY: the caller guarantees `name` is a valid NUL-terminated string.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    if name != TRACE_FILE_ENV.to_bytes() {
        write_read(name);
    }
    leave();
}

fn enter() -> bool {
    IN_HOOK
        .try_with(|busy| !busy.replace(true))
        .unwrap_or(false)
}

fn leave() {
    let _ = IN_HOOK.try_with(|busy| busy.set(false));
}

fn write_read(name: &[u8]) {
    if let Some(sink) = SINK.get_or_init(Sink::open) {
        sink.write_read(name);
    }
}

/// Where events go: the trace file, opened once per process.
struct Sink {
    fd: c_int,
    program: [u8; PROGRAM_CAPACITY],
    program_len: usize,
}

impl Sink {
    fn open() -> Option<Self> {
        let getenv = next_symbol(&REAL_GETENV, c"getenv")?;
        // SAFETY: `TRACE_FILE_ENV` is a NUL-terminated string.
        let path = unsafe { getenv(TRACE_FILE_ENV.as_ptr()) };
        if path.is_null() {
            return None;
        }
        // SAFETY: `getenv` returned a non-null pointer to a NUL-terminated string.
        let path = unsafe { CStr::from_ptr(path) };
        if path.is_empty() {
            return None;
        }
        let flags = libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_CLOEXEC;
        let mode: libc::c_uint = 0o644;
        // SAFETY: `path` is a NUL-terminated string and `mode` is the variadic argument that
        // `O_CREAT` requires.
        let fd = unsafe { libc::open(path.as_ptr(), flags, mode) };
        if fd < 0 {
            return None;
        }
        let mut program = [0_u8; PROGRAM_CAPACITY];
        let program_len = read_program_name(&mut program);
        Some(Self {
            fd,
            program,
            program_len,
        })
    }

    fn write_read(&self, name: &[u8]) {
        let pid = std::process::id();
        if !SEEN.first(pid, name) {
            return;
        }
        let program = &self.program[..self.program_len];
        let event = line::read_event(name, program, pid, now_millis());
        if let Some(bytes) = event.as_bytes() {
            // SAFETY: `bytes` is valid for reads of its length and `fd` stays open for the life
            // of the process image (it is closed on exec only).
            let _ = unsafe { libc::write(self.fd, bytes.as_ptr().cast(), bytes.len()) };
        }
    }
}

/// Reads `/proc/self/comm` into `buffer` without allocating and returns the name length.
fn read_program_name(buffer: &mut [u8; PROGRAM_CAPACITY]) -> usize {
    let path = c"/proc/self/comm";
    let flags = libc::O_RDONLY | libc::O_CLOEXEC;
    // SAFETY: `path` is a NUL-terminated string.
    let fd = unsafe { libc::open(path.as_ptr(), flags) };
    let mut len = 0;
    if fd >= 0 {
        // SAFETY: `buffer` is valid for writes of its full length.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        // SAFETY: `fd` was opened above and is closed exactly once.
        unsafe { libc::close(fd) };
        let read = usize::try_from(read).unwrap_or(0);
        len = line::trim_program(&buffer[..read]).len();
    }
    if len == 0 {
        buffer[..UNKNOWN_PROGRAM.len()].copy_from_slice(UNKNOWN_PROGRAM);
        len = UNKNOWN_PROGRAM.len();
    }
    len
}

fn now_millis() -> u64 {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH);
    let millis = elapsed.map_or(0, |since| since.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}
