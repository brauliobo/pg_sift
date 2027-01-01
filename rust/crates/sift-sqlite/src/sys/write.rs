//! Temporary: how the C half of the extension buffers and writes segments. It goes when `write.c` is Rust.

use sift_abi::engine::CSiftSegEntry;
use sift_host::SiftError;

use super::merge::Snapshot;
use super::{Failure, Store, slice_at};
use crate::merge::Written;
use crate::write::{Edit, Pending, delete_key};

/// `SqAddCall` of `sqlite/api.h`. Only C makes one: what it points to stays valid during the call.
#[repr(C)]
#[derive(Debug)]
pub struct AddCall<'c> {
    text: *const u8,
    len: usize,
    opts: &'c super::Options,
}

/// `SqWriteCall` of `sqlite/build.c`.
#[repr(C)]
#[derive(Debug)]
pub struct WriteCall<'c> {
    store: &'c Store,
    generation: u64,
    budget: usize,
    opts: &'c super::Options,
    chunk_bytes: u32,
    blocks: u32,
    entry: CSiftSegEntry,
}

impl AddCall<'_> {
    fn add_to(&self, pending: &mut Pending, key: u64) -> Result<(), SiftError> {
        // SAFETY: SqAddCall holds the text buffer through the call.
        let text = unsafe { slice_at(self.text, self.len) };
        pending.add(key, text, self.opts.positions, || self.opts.analyzer())
    }
}

#[repr(C)]
#[derive(Debug)]
#[expect(dead_code, reason = "SQLite constructs SqInvOp in C")]
pub enum InvOp<'a> {
    Free,
    Clear,
    Empty,
    Postings,
    Bytes,
    Remove(u64),
    Add(u64, &'a AddCall<'a>, &'a mut Failure),
    Write(&'a mut WriteCall<'a>, &'a mut Failure),
    Prepare([u64; 2], usize),
}

#[derive(Debug)]
pub struct TableState {
    pending: Pending,
    pub(super) cache: crate::search::QueryCache,
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_inv_op(slot: &mut Option<Box<TableState>>, op: InvOp<'_>) -> u64 {
    fn state(slot: &mut Option<Box<TableState>>) -> &mut TableState {
        slot.get_or_insert_with(|| Box::new(TableState { pending: Pending::new(), cache: Default::default() }))
    }
    let pending = slot.as_deref_mut().map(|s| &mut s.pending);
    match op {
        InvOp::Free => *slot = None,
        InvOp::Prepare(content, bytes) => state(slot).cache.prepare(content, bytes),
        InvOp::Clear => {
            if let Some(pending) = pending {
                pending.clear();
            }
        }
        InvOp::Empty => return u64::from(pending.is_none_or(|p| p.is_empty())),
        InvOp::Postings => return pending.map_or(0, |p| p.postings()),
        InvOp::Bytes => return pending.map_or(0, |p| p.bytes()),
        InvOp::Remove(key) => return u64::from(pending.is_some_and(|p| p.remove(key))),
        InvOp::Add(key, add, failure) => {
            failure.of(add.add_to(&mut state(slot).pending, key));
        }
        InvOp::Write(call, failure) => {
            if let Some(pending) = pending {
                failure.of(call.write(pending));
            }
        }
    }
    0
}

impl WriteCall<'_> {
    fn write(&mut self, pending: &mut Pending) -> Result<(), SiftError> {
        let spec = self.opts.segment(self.generation, self.opts.positions);
        let written = pending.write(spec, self.store, self.chunk_bytes as usize, self.blocks, self.budget);
        if let Some(Written { entry, blocks }) = written? {
            (self.entry, self.blocks) = (entry, blocks);
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_inv_delete(view: &Snapshot<'_>, key: u64, edits: &mut [Edit; 3], failure: &mut Failure) -> u64 {
    let (pages, segments, _) = view.inputs();
    let Some((generation, changes)) = failure.of(delete_key(&pages, segments, key)).flatten() else { return 0 };
    *edits = changes;
    generation
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_verify_segment(
    view: &Snapshot<'_>,
    entry: &CSiftSegEntry,
    opts: &super::Options,
    failure: &mut Failure,
) -> u64 {
    let (pages, _, _) = view.inputs();
    failure
        .of(sift_bm25::read::verify_segment(pages, entry, opts.k1 as f32, opts.b as f32, opts.fields[0] != 0))
        .map_or(0, |stats| stats.live_docs)
}
