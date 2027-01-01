use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource};

use crate::segment::attributes::AttributeState;

/// What a write borrows from its caller.
pub trait Workspace {
    type Spool: Spool;

    /// Bytes the write may hold in memory.
    fn budget(&self) -> usize;

    /// Minimum document frequency for considering grouped postings.
    fn grouped_min_df(&self) -> u32 {
        crate::posting::SIFT_GROUPED_MIN_DF as u32
    }

    /// Maximum encoded bytes in one dictionary block.
    fn dict_block_bytes(&self) -> u32 {
        u16::MAX as u32
    }

    /// Temporary bytes that stay in memory up to `memory`. They are read in any order.
    fn spool(&self, memory: usize) -> Result<Self::Spool, SiftError>;

    /// Temporary bytes that are read in order, from the start or from a mark.
    fn run(&self) -> Result<Self::Spool, SiftError> {
        self.spool(0)
    }

    /// Lets the caller stop the write or slow it down.
    fn check(&self) -> Result<(), SiftError>;

    fn docs_written(&self, _done: u64) -> Result<(), SiftError> {
        Ok(())
    }

    /// Reads the stored columns of rows of a table page that came without them: all rows of a column, then the next.
    /// A state that is left as it is means that the row cannot be read.
    fn read_attributes(
        &self,
        _block: u32,
        _offsets: &[u16],
        _values: &mut [i64],
        _states: &mut [AttributeState],
    ) -> Result<(), SiftError> {
        Err(SiftError::invariant("sift: documents without the columns stored beside them"))
    }
}

/// A place in a spool where a reader can start. It is valid in every process that can open the spool.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SpoolMark(pub u64);

/// Bytes that are appended first and then read, any number of times.
pub trait Spool: ByteSink {
    type Reader<'s>: ByteSource
    where
        Self: 's;

    /// Makes the next byte a place where a reader can start.
    fn mark(&mut self) -> Result<SpoolMark, SiftError>;

    /// The bytes from `from` on. A reader costs little: code makes one for each piece it needs.
    fn reader(&self, from: SpoolMark) -> Result<Self::Reader<'_>, SiftError>;

    /// Bytes a reader holds in memory.
    fn reader_memory(&self) -> usize;
}

impl Spool for Vec<u8> {
    type Reader<'s> = &'s [u8];

    fn mark(&mut self) -> Result<SpoolMark, SiftError> {
        Ok(SpoolMark(self.len() as u64))
    }

    fn reader(&self, from: SpoolMark) -> Result<&[u8], SiftError> {
        self.get(from.0 as usize..).ok_or_else(|| SiftError::invariant("sift: a spool is read after its end"))
    }

    fn reader_memory(&self) -> usize {
        0
    }
}

pub(super) fn read_all<S: Spool>(spool: &S) -> Result<S::Reader<'_>, SiftError> {
    spool.reader(SpoolMark::default())
}
