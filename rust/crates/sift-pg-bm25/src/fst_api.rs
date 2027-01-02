use crate::host::{ContextBox, pg_mcxt_current};
use sift_bm25::dict::fst::FstBuilder;
use sift_host::SiftError;
const FST_FLUSH_CHUNK: usize = 4096;
pub use sift_bm25::dict::fst::FstHeader as CSiftFstHeader;
#[derive(Debug)]
pub(crate) struct FstStream(ContextBox<FstBuilder>);

impl FstStream {
    crate::pg_safe_methods! {
    pub(crate) fn new() -> Result<Self, SiftError> { ContextBox::new(pg_mcxt_current().as_ref(), FstBuilder::new()).map(Self) }
    }

    pub(crate) fn add(
        &mut self,
        term: &[u8],
        value: u64,
        write: impl FnOnce(&[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        self.0.add(term, value)?;
        if self.0.buffered_len() >= FST_FLUSH_CHUNK {
            write(&self.0.take_chunk())?;
        }
        Ok(())
    }

    pub(crate) fn estimate(&self) -> u64 {
        self.0.estimated_bytes()
    }

    pub(crate) fn finish(mut self, write: impl FnOnce(&[u8]) -> Result<(), SiftError>) -> Result<(), SiftError> {
        self.0.seal_with_hash::<fn(&[u8]) -> u64>(None);
        let chunk = self.0.take_chunk();
        self.0.finish();
        if chunk.is_empty() { Ok(()) } else { write(&chunk) }
    }

    pub(crate) fn discard(self) {
        self.0.finish();
    }
}
