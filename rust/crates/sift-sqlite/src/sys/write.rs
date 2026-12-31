//! Temporary: how the C half of the extension buffers and writes segments. It goes when `write.c` is Rust.

use core::ffi::{c_char, c_int};

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::{AnalyzerConfig, Stemmer};
use sift_bm25::seg_abi_consts::SIFT_SEGFMT_RANKBITS;
use sift_bm25::write::SegmentSpec;
use sift_host::SiftError;

use super::{Failure, Store, slice_at, text_at};
use crate::merge::Written;
use crate::write::Pending;

const OP_FREE: c_int = 0;
const OP_CLEAR: c_int = 1;
const OP_EMPTY: c_int = 2;
const OP_POSTINGS: c_int = 3;
const OP_BYTES: c_int = 4;
const OP_REMOVE: c_int = 5;
const OP_ADD: c_int = 6;

/// `SqAddCall` of `sqlite/api.h`. Only C makes one: what it points to stays valid during the call.
#[repr(C)]
#[derive(Debug)]
pub struct AddCall {
    text: *const u8,
    len: usize,
    stemmer: *const c_char,
    fields: *const c_char,
    prefix_len: c_int,
    case_fold: bool,
    accent_fold: bool,
    keyword: bool,
    positions: bool,
}

/// `SqWriteCall` of `sqlite/build.c`.
#[repr(C)]
#[derive(Debug)]
pub struct WriteCall<'c> {
    store: &'c Store,
    generation: u64,
    budget: usize,
    k1: f32,
    b: f32,
    chunk_bytes: u32,
    blocks: u32,
    positions: bool,
    entry: CSiftSegEntry,
}

impl AddCall {
    fn add_to(&self, pending: &mut Pending, key: u64) -> Result<(), SiftError> {
        // SAFETY: the promise of `AddCall`; `text` has `len` bytes and the names end with a zero.
        let (text, stemmer, fields) =
            unsafe { (slice_at(self.text, self.len), text_at(self.stemmer), text_at(self.fields)) };
        pending.add(key, text, self.positions, || {
            let stemmer = Stemmer::builtin(stemmer.as_bytes())
                .ok_or_else(|| SiftError::invariant("a stemmer that this build does not have"))?;
            let mut analyzer = AnalyzerConfig::new(self.case_fold, self.accent_fold, stemmer);
            analyzer.prefix_len = self.prefix_len as u8;
            analyzer.fields = fields.split(',').filter(|name| !name.is_empty()).map(str::to_owned).collect();
            analyzer.keyword = self.keyword;
            Ok(analyzer)
        })
    }
}

/// Operations on a pending write buffer (`OP_*`).
#[unsafe(no_mangle)]
pub extern "C" fn sq_inv_op(
    slot: &mut Option<Box<Pending>>,
    op: c_int,
    key: u64,
    add: Option<&AddCall>,
    failure: Option<&mut Failure>,
) -> u64 {
    match op {
        OP_FREE => {
            *slot = None;
            0
        }
        OP_CLEAR => {
            if let Some(pending) = slot.as_deref_mut() {
                pending.clear();
            }
            0
        }
        OP_EMPTY => u64::from(slot.as_deref().is_none_or(Pending::is_empty)),
        OP_POSTINGS => slot.as_deref().map_or(0, Pending::postings),
        OP_BYTES => slot.as_deref().map_or(0, Pending::bytes),
        OP_REMOVE => u64::from(slot.as_deref_mut().is_some_and(|pending| pending.remove(key))),
        OP_ADD => {
            let Some(add) = add else { return 0 };
            let pending = slot.get_or_insert_with(|| Box::new(Pending::new()));
            let res = add.add_to(pending, key);
            if let Some(failure) = failure {
                failure.of(res);
            }
            0
        }
        _ => 0,
    }
}

/// Writes the live documents of `slot` as one segment. `call.entry.gen` stays 0 when nothing is left or `failure` is set.
#[unsafe(no_mangle)]
pub extern "C" fn sq_inv_write_segment(
    slot: &mut Option<Box<Pending>>,
    call: &mut WriteCall<'_>,
    failure: &mut Failure,
) {
    let Some(pending) = slot.as_deref_mut() else { return };
    let spec = SegmentSpec {
        generation: call.generation,
        format: SIFT_SEGFMT_RANKBITS,
        positions: call.positions,
        k1: call.k1,
        b: call.b,
        fields: 0,
    };
    let written = pending.write(spec, call.store, call.chunk_bytes as usize, call.blocks, call.budget);
    if let Some(Written { entry, blocks }) = failure.of(written).flatten() {
        (call.entry, call.blocks) = (entry, blocks);
    }
}
