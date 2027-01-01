use core::marker::PhantomData;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_base::sys::pg::{self, BufFile};

/// A temporary file, deleted when this value goes away.
pub(crate) struct SearchTempFile<'a> {
    file: *mut BufFile,
    context: PhantomData<McxtRef<'a>>,
}

impl<'a> SearchTempFile<'a> {
    pub(crate) fn create(cx: McxtRef<'a>) -> Result<Self, PgError> {
        // SAFETY: the file lives in the context that is current.
        let file = cx.switch(|| guard(|| unsafe { pg::BufFileCreateTemp(false) }))?;
        Ok(Self { file, context: PhantomData })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), PgError> {
        // SAFETY: this value owns the file, which copies the bytes.
        guard(|| unsafe { pg::BufFileWrite(self.file, bytes.as_ptr().cast(), bytes.len()) })
    }

    /// Moves to the byte at `offset`, where the next write goes.
    pub(crate) fn seek(&mut self, offset: usize) -> Result<(), PgError> {
        // SAFETY: this value owns the file.
        match guard(|| unsafe { pg::BufFileSeek(self.file, 0, offset as i64, 0) })? {
            0 => Ok(()),
            _ => Err(SiftError::invariant("sift: could not seek in build text").into()),
        }
    }

    /// Fills `bytes` from `offset` on.
    pub(crate) fn read_at(&mut self, offset: usize, bytes: &mut [u8]) -> Result<(), PgError> {
        self.seek(offset)?;
        // SAFETY: the call writes no more than the bytes of the buffer, or raises.
        guard(|| unsafe { pg::BufFileReadExact(self.file, bytes.as_mut_ptr().cast(), bytes.len()) })
    }
}

impl Drop for SearchTempFile<'_> {
    fn drop(&mut self) {
        // Closing writes what is left in the buffer. That can fail, but nobody reads the file any more, and the
        // resource owner of the transaction closes it then.
        // SAFETY: only this value uses the file, whose context is still live.
        drop(guard(|| unsafe { pg::BufFileClose(self.file) }));
    }
}
