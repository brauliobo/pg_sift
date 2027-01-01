use core::{
    marker::PhantomData,
    ptr::{self, NonNull},
};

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
        let mut file = ptr::null_mut();
        // SAFETY: the buffer is allocated in the borrowed context, and this owner is its only user.
        owner.switch(|| unsafe { crate::host_result!(c::sift_host_buffile_create_temp(false, &raw mut file)) })?;
        let file = NonNull::new(file).ok_or_else(|| SiftError::invariant("no temporary file"))?;
        Ok(Self { file, owner: PhantomData })
    }
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        // SAFETY: this owner keeps the file open.
        unsafe { c::buffile_write(self.file.as_ptr(), bytes.as_ptr(), bytes.len()) }
    }
    pub fn rewind(&mut self) -> Result<(), SiftError> {
        // SAFETY: this owner keeps the file open.
        unsafe { c::buffile_seek(self.file.as_ptr(), 0, 0, 0) }
    }
    /// Moves to `offset` bytes from the start.
    pub fn seek(&mut self, offset: i64) -> Result<(), SiftError> {
        // SAFETY: this owner keeps the file open.
        unsafe { c::buffile_seek(self.file.as_ptr(), 0, offset, 0) }
    }
    pub fn read_exact(&mut self, bytes: &mut [u8]) -> Result<(), SiftError> {
        // SAFETY: this owner keeps the file open.
        unsafe { c::buffile_read_exact(self.file.as_ptr(), bytes.as_mut_ptr(), bytes.len()) }
    }
}

impl Drop for TempFile<'_> {
    fn drop(&mut self) {
        // SAFETY: this owner is unique and the file is still open.
        unsafe { c::sift_host_buffile_close(self.file.as_ptr()) };
    }
}
