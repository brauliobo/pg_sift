//! Read-only file mapping for immutable segment files.
use core::ffi::c_int;
use core::fmt;
use core::ptr::NonNull;
use std::fs::File;
use std::os::fd::AsRawFd;

use sift_host::SiftError;

const PROT_READ: c_int = 1;
const MAP_PRIVATE: c_int = 2;

unsafe extern "C" {
    fn mmap(addr: *mut u8, length: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, length: usize) -> c_int;
}

pub(crate) fn map_failed() -> SiftError {
    SiftError::invalid("sift: could not map a segment file")
}

/// An immutable file mapped read-only in this process.
pub struct MappedFile {
    base: NonNull<u8>,
    len: usize,
}

impl fmt::Debug for MappedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedFile").field("len", &self.len).finish_non_exhaustive()
    }
}

// SAFETY: the mapping is read-only and owned by this value until drop.
unsafe impl Send for MappedFile {}
// SAFETY: nothing mutates the mapped bytes.
unsafe impl Sync for MappedFile {}

impl MappedFile {
    /// Maps `path` read-only when its byte length is in `min_bytes..=max_bytes`.
    pub fn open(path: &str, min_bytes: usize, max_bytes: usize) -> Result<Self, SiftError> {
        let open_err = |why| SiftError::invalid(format!("sift: could not open segment file \"{path}\": {why}"));
        let file = File::open(path).map_err(open_err)?;
        let size = file.metadata().map_err(open_err)?.len();
        let len =
            usize::try_from(size).ok().filter(|&len| (min_bytes..=max_bytes).contains(&len)).ok_or_else(map_failed)?;
        // SAFETY: `file` is open for reading and `len > 0` matches its size.
        let addr = unsafe { mmap(core::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0) };
        if addr == usize::MAX as *mut u8 {
            return Err(map_failed());
        }
        let base = NonNull::new(addr).ok_or_else(map_failed)?;
        Ok(Self { base, len })
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `base` was mapped read-only for `len` bytes and lives until `Drop`.
        unsafe { core::slice::from_raw_parts(self.base.as_ptr(), self.len) }
    }
}

impl Drop for MappedFile {
    fn drop(&mut self) {
        // SAFETY: `base` and `len` came from a successful `mmap` in `MappedFile::open`.
        unsafe {
            let _ = munmap(self.base.as_ptr(), self.len);
        }
    }
}
