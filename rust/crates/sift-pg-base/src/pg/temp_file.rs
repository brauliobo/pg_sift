use core::{marker::PhantomData, ptr::NonNull};

use sift_abi::HostBufFile;
use sift_host::SiftError;

use super::{McxtOps, McxtRef};
use crate::c;

/// A temporary file of this transaction, whose buffer lives in a context. Drop closes and removes it.
#[derive(Debug)]
pub struct TempFile<'m> {
    file: NonNull<HostBufFile>,
    owner: PhantomData<McxtRef<'m>>,
}

impl<'m> TempFile<'m> {
    pub fn create(owner: McxtRef<'m>) -> Result<Self, SiftError> {
        let file = owner.switch(|| c::buffile_create_temp(false))?;
        Ok(Self { file, owner: PhantomData })
    }
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        c::buffile_write_bytes(self.file, bytes)
    }
    pub fn rewind(&mut self) -> Result<(), SiftError> {
        c::buffile_seek_pos(self.file, 0, 0, 0)
    }
    /// Moves to `offset` bytes from the start.
    pub fn seek(&mut self, offset: i64) -> Result<(), SiftError> {
        c::buffile_seek_pos(self.file, 0, offset, 0)
    }
    pub fn read_exact(&mut self, bytes: &mut [u8]) -> Result<(), SiftError> {
        c::buffile_read_bytes(self.file, bytes)
    }
}

impl Drop for TempFile<'_> {
    fn drop(&mut self) {
        c::buffile_close_file(Some(self.file));
    }
}
