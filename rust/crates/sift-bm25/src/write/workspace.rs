use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource};

/// What a write borrows from its caller.
pub trait Workspace {
    type Spool: Spool;

    /// Bytes the write may hold in memory.
    fn budget(&self) -> usize;

    /// Temporary bytes that stay in memory up to `memory`.
    fn spool(&self, memory: usize) -> Result<Self::Spool, SiftError>;

    /// Lets the caller stop the write or slow it down.
    fn check(&self) -> Result<(), SiftError>;

    fn docs_written(&self, _done: u64) -> Result<(), SiftError> {
        Ok(())
    }
}

/// Bytes that are appended first and then read, any number of times.
pub trait Spool: ByteSink {
    type Reader<'s>: ByteSource
    where
        Self: 's;

    fn reader(&self) -> Result<Self::Reader<'_>, SiftError>;
}

impl Spool for Vec<u8> {
    type Reader<'s> = &'s [u8];

    fn reader(&self) -> Result<&[u8], SiftError> {
        Ok(self)
    }
}
