//! Temporary: how the C half of the extension calls the merge. It goes when the directory of a table is Rust.

use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::abi_consts::SIFT_SEG_POSITIONS;
use sift_host::SiftError;

use super::search::CachePages;
use super::{ChunkBlobs, Connection, Failure, Store, api, slice_at, text_at};
use crate::merge::{Written, merge, pick};
use crate::store::{NewRows, PageStore};

/// Enough for the parts of one segment, which are each read in order.
const MERGE_CACHE_BYTES: usize = 1 << 20;

#[repr(C)]
#[derive(Debug)]
pub struct Snapshot<'c> {
    store: &'c Store,
    schema: *const c_char,
    name: *const c_char,
    segments: *const CSiftSegEntry,
    count: u32,
    blocks: u32,
}

impl Snapshot<'_> {
    pub(super) fn inputs(&self) -> (CachePages<'_>, &[CSiftSegEntry], String) {
        // SAFETY: sq_snapshot borrows the store names and the selected entries for this call.
        let (schema, name, segments) =
            unsafe { (text_at(self.schema), text_at(self.name), slice_at(self.segments, self.count as usize)) };
        (CachePages { store: self.store, name: name.into(), blocks: self.blocks }, segments, schema)
    }
}

/// `SqMergeCall` of `sqlite/merge.c`. Only C makes one: what it points to is there and does not change during the call.
#[repr(C)]
pub struct MergeCall<'c> {
    view: Snapshot<'c>,
    routines: &'c api::sqlite3_api_routines,
    db: &'c api::sqlite3,
    selected: Option<&'c mut [MaybeUninit<u64>; sift_host::pg_consts::SIFT_DIR_POLICY_MAX as usize]>,
    fanin: c_int,
    force: bool,
    generation: u64,
    budget: usize,
    opts: &'c super::Options,
    chunk_bytes: u32,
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
    fn run(&mut self) -> Result<c_int, SiftError> {
        let (pages, segments, schema) = self.view.inputs();
        if let Some(out) = &mut self.selected {
            let gens = pick(pages, segments, self.force, self.fanin)?;
            for (slot, generation) in out.iter_mut().zip(&gens) {
                slot.write(*generation);
            }
            return Ok(gens.len() as c_int);
        }
        let connection = Connection::require(self.routines, self.db)?;
        let row_bytes = self.chunk_bytes as usize;
        let store = PageStore::new(ChunkBlobs::new(connection, &schema, &pages.name)?, row_bytes, MERGE_CACHE_BYTES);
        store.set_blocks(pages.blocks);
        let positions = segments.iter().all(|segment| segment.flags & SIFT_SEG_POSITIONS != 0);
        let spec = self.opts.segment(self.generation, positions);
        if let Some(Written { entry, blocks }) =
            merge(&store, segments, spec, pages.store, row_bytes, pages.blocks, self.budget)?
        {
            (self.entry, self.view.blocks) = (entry, blocks);
        }
        Ok(0)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_merge_segments(call: &mut MergeCall<'_>, failure: &mut Failure) -> c_int {
    failure.of(call.run()).unwrap_or_default()
}
