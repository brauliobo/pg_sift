//! Temporary: how the C half of the extension calls the merge. It goes when the directory of a table is Rust.

use core::ffi::c_char;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::abi_consts::SIFT_SEG_POSITIONS;
use sift_bm25::seg_abi_consts::SIFT_SEGFMT_RANKBITS;
use sift_bm25::write::SegmentSpec;
use sift_host::SiftError;

use super::{ChunkBlobs, Connection, Failure, Store, api, slice_at, text_at};
use crate::merge::{Written, merge};
use crate::store::{NewRows, PageStore};

/// Enough for the parts of one segment, which are each read in order.
const MERGE_CACHE_BYTES: usize = 1 << 20;

/// `SqMergeCall` of `sqlite/merge.c`. Only C makes one: what it points to is there and does not change during the call.
#[repr(C)]
pub struct MergeCall<'c> {
    store: &'c Store,
    routines: &'c api::sqlite3_api_routines,
    db: &'c api::sqlite3,
    schema: *const c_char,
    table: *const c_char,
    segments: *const CSiftSegEntry,
    segment_count: usize,
    generation: u64,
    budget: usize,
    k1: f32,
    b: f32,
    chunk_bytes: u32,
    blocks: u32,
    entry: CSiftSegEntry,
}

unsafe extern "C" {
    fn sq_put_chunk(store: &Store, row: i64, bytes: *const u8, len: usize, failure: &mut Failure);
}

impl NewRows for &Store {
    fn insert(&mut self, row: i64, bytes: &[u8]) -> Result<(), SiftError> {
        let mut failure = Failure::NONE;
        // SAFETY: the function reads `len` bytes.
        unsafe { sq_put_chunk(self, row, bytes.as_ptr(), bytes.len(), &mut failure) };
        failure.check()
    }
}

impl MergeCall<'_> {
    fn run(&self) -> Result<Option<Written>, SiftError> {
        // SAFETY: the promise of `MergeCall`; the names end with a zero.
        let (schema, table, segments) =
            unsafe { (text_at(self.schema), text_at(self.table), slice_at(self.segments, self.segment_count)) };
        let connection = Connection::new(self.routines, self.db)
            .ok_or_else(|| SiftError::invariant("sift: this SQLite lacks a function"))?;
        let row_bytes = self.chunk_bytes as usize;
        let store = PageStore::new(ChunkBlobs::new(connection, &schema, &table)?, row_bytes, MERGE_CACHE_BYTES);
        store.set_blocks(self.blocks);
        let spec = SegmentSpec {
            generation: self.generation,
            format: SIFT_SEGFMT_RANKBITS,
            positions: segments.iter().all(|segment| segment.flags & SIFT_SEG_POSITIONS != 0),
            k1: self.k1,
            b: self.b,
            fields: 0,
        };
        merge(&store, segments, spec, self.store, row_bytes, self.blocks, self.budget)
    }
}

/// Merges segments. The entry keeps a generation of zero when no document is left, or when `failure` is set.
#[unsafe(no_mangle)]
pub extern "C" fn sq_merge_segments(call: &mut MergeCall<'_>, failure: &mut Failure) {
    if let Some(Written { entry, blocks }) = failure.of(call.run()).flatten() {
        (call.entry, call.blocks) = (entry, blocks);
    }
}
