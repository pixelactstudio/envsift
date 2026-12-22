//! A question to the kernel that no library asks for us: which user namespace owns a mount
//! namespace.

#![expect(
    unsafe_code,
    reason = "neither the standard library nor rustix has a function for this call"
)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr;

use rustix::ioctl::{Ioctl, IoctlOutput, Opcode, ioctl, opcode};

/// `NS_GET_USERNS` in the kernel's `nsfs.h`.
struct GetOwner;

// SAFETY: the kernel ignores the argument of this call and writes nothing to our memory.
unsafe impl Ioctl for GetOwner {
    type Output = OwnedFd;

    const IS_MUTATING: bool = false;

    fn opcode(&self) -> Opcode {
        opcode::none(0xb7, 1)
    }

    fn as_ptr(&mut self) -> *mut c_void {
        ptr::null_mut()
    }

    unsafe fn output_from_ptr(
        output: IoctlOutput,
        _argument: *mut c_void,
    ) -> rustix::io::Result<OwnedFd> {
        // SAFETY: the call succeeded, so this is a new descriptor that only we know.
        Ok(unsafe { OwnedFd::from_raw_fd(output) })
    }
}

/// The user namespace that owns a mount namespace. Only who has rights in that one can change
/// what is mounted.
pub fn owner_of(mount: &File) -> io::Result<File> {
    // SAFETY: the call takes no memory from us. On a file that is no namespace it only fails.
    let owner = unsafe { ioctl(mount, GetOwner) }?;
    Ok(File::from(owner))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    use super::*;

    #[test]
    fn finds_the_owner() {
        let mount = File::open("/proc/self/ns/mnt").unwrap();
        let owner = owner_of(&mount).unwrap().metadata().unwrap();
        let own = fs::metadata("/proc/self/ns/user").unwrap();
        assert_eq!(owner.ino(), own.ino());
        assert!(owner_of(&File::open("/dev/null").unwrap()).is_err());
    }
}
