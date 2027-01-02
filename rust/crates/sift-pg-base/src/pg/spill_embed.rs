//! The spill files of an embedded library. Its host keeps them, and no other process can open one.

use core::ffi::CStr;
use core::marker::PhantomData;
use core::ptr::NonNull;

use sift_abi::HostBufFile;
use sift_host::SiftError;
use sift_pg_sys::pg::FileSet;

use super::spill::SEEK_SET;
use super::{FileSetRef, SharedSpill, SpillFile, SpillPos};
use crate::c::{buffile_close_file, buffile_create_temp, buffile_read_bytes, buffile_seek_pos, buffile_write_bytes};

/// Dropping a file removes it. Between a write and a read there must be a seek.
pub(super) type Handle = NonNull<HostBufFile>;
pub(super) type Set = ();

impl SpillFile {
    pub fn for_query() -> Result<Self, SiftError> {
        Ok(Self(buffile_create_temp(false)?, PhantomData))
    }

    pub fn open_in(_set: FileSetRef<'_>, _name: &CStr) -> Result<Self, SiftError> {
        Err(no_file_sets())
    }

    /// Writes at the position and moves it.
    pub fn write(&self, bytes: &[u8]) -> Result<(), SiftError> {
        buffile_write_bytes(self.0, bytes)
    }

    /// Fills `dst` from the position and moves it. A file that ends before is an error.
    pub fn read(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        buffile_read_bytes(self.0, dst)
    }

    pub fn seek(&self, to: SpillPos) -> Result<(), SiftError> {
        buffile_seek_pos(self.0, to.part, to.at, SEEK_SET)
    }

    pub fn rewind(&self) -> Result<(), SiftError> {
        self.seek(SpillPos::default())
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        buffile_close_file(Some(self.0));
    }
}

fn no_file_sets() -> SiftError {
    SiftError::invariant("this host has no files that processes share")
}

impl FileSetRef<'_> {
    /// # Safety
    /// As with PostgreSQL. The set is not used here.
    pub const unsafe fn from_raw(_set: NonNull<FileSet>) -> Self {
        Self((), PhantomData)
    }

    pub fn delete(self, _name: &CStr) -> Result<(), SiftError> {
        Err(no_file_sets())
    }
}

impl<'a> SharedSpill<'a> {
    pub fn create_in(_set: FileSetRef<'a>, _name: &CStr) -> Result<Self, SiftError> {
        Err(no_file_sets())
    }

    pub fn finish(self) -> Result<(), SiftError> {
        Err(no_file_sets())
    }
}
