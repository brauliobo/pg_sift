//! The spill files of an embedded library. Its host keeps them, and no other process can open one.

use core::ffi::{CStr, c_int};
use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr::{self, NonNull};

use sift_abi::HostBufFile;
use sift_host::SiftError;
use sift_pg_sys::pg::FileSet;

use super::SpillPos;
use crate::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write,
};
use crate::host_result;

const SEEK_SET: c_int = 0;

/// A temporary file with one position for reads and writes. Dropping it removes the file. Zero bytes are `None`.
///
/// Between a write and a read there must be a seek.
#[derive(Debug)]
#[repr(transparent)]
pub struct SpillFile(NonNull<HostBufFile>);

impl SpillFile {
    pub fn for_query() -> Result<Self, SiftError> {
        let mut file = ptr::null_mut();
        // SAFETY: the host fills the pointer or reports an error.
        unsafe { host_result!(sift_host_buffile_create_temp(false, &raw mut file)) }?;
        NonNull::new(file).map(Self).ok_or_else(|| SiftError::invariant("the host made no spill file"))
    }

    pub fn open_in(_set: FileSetRef<'_>, _name: &CStr) -> Result<Self, SiftError> {
        Err(no_file_sets())
    }

    /// Writes at the position and moves it.
    pub fn write(&self, bytes: &[u8]) -> Result<(), SiftError> {
        // SAFETY: the file is open.
        unsafe { host_result!(sift_host_buffile_write(self.0.as_ptr(), bytes.as_ptr(), bytes.len())) }
    }

    /// Fills `dst` from the position and moves it. A file that ends before is an error.
    pub fn read(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        // SAFETY: the file is open and `dst` has room for its length.
        unsafe { host_result!(sift_host_buffile_read_exact(self.0.as_ptr(), dst.as_mut_ptr(), dst.len())) }
    }

    pub fn seek(&self, to: SpillPos) -> Result<(), SiftError> {
        // SAFETY: the file is open.
        unsafe { host_result!(sift_host_buffile_seek(self.0.as_ptr(), to.part, to.at, SEEK_SET)) }
    }

    pub fn rewind(&self) -> Result<(), SiftError> {
        self.seek(SpillPos::default())
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        // SAFETY: the file is open, and nobody uses it after this.
        unsafe { sift_host_buffile_close(self.0.as_ptr()) };
    }
}

fn no_file_sets() -> SiftError {
    SiftError::invariant("this host has no files that processes share")
}

#[derive(Copy, Clone, Debug)]
pub struct FileSetRef<'a>(PhantomData<&'a FileSet>);

impl FileSetRef<'_> {
    /// # Safety
    /// As with PostgreSQL. The set is not used here.
    pub const unsafe fn from_raw(_set: NonNull<FileSet>) -> Self {
        Self(PhantomData)
    }

    pub fn delete(self, _name: &CStr) -> Result<(), SiftError> {
        Err(no_file_sets())
    }
}

#[derive(Debug)]
#[repr(transparent)]
pub struct SharedSpill<'a>(SpillFile, PhantomData<FileSetRef<'a>>);

impl<'a> SharedSpill<'a> {
    pub fn create_in(_set: FileSetRef<'a>, _name: &CStr) -> Result<Self, SiftError> {
        Err(no_file_sets())
    }

    pub fn finish(self) -> Result<(), SiftError> {
        Err(no_file_sets())
    }
}

impl Deref for SharedSpill<'_> {
    type Target = SpillFile;

    fn deref(&self) -> &SpillFile {
        &self.0
    }
}
