//! `LD_PRELOAD` shim for `envsift trace`: records which environment variables native code reads.
//!
//! Shipped as `libenvsift_trace.so`. When it is preloaded, it interposes `getenv` and
//! `secure_getenv`, forwards every call to libc unchanged and appends one JSON line for the
//! first time a process asks for each name to the file named by `ENVSIFT_TRACE_FILE`:
//!
//! ```text
//! {"t":"read","var":"HOME","by":"<program>","runtime":"native","pid":1234,"ts":1700000000000}
//! ```
//!
//! `by` is the program name from `/proc/self/comm`. Values are never recorded. Each event is a
//! single `write(2)` to a file opened with `O_APPEND`, so lines from several processes do not
//! interleave. A thread-local guard stops the shim from tracing its own lookups.
//!
//! The library is empty on platforms other than Linux.

#[cfg(any(target_os = "linux", test))]
mod line;
#[cfg(any(target_os = "linux", test))]
mod seen;
#[cfg(all(target_os = "linux", not(test)))]
mod shim;
