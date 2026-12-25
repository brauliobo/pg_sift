//! Portable Rust replacement for `src/bm25/writer.c` (deleted).
//!
//! Writes immutable BM25 segments (DOCMAP, INCLUDE attributes, field lengths,
//! postings, dictionary, LIVE/LIVE2 pages, header, and directory entry) across
//! PostgreSQL, SQLite, and MariaDB with zero `longjmp` across Rust frames.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use crate::flip1_bm25::SiftTermInfo;

use super::seg_abi::{
    CSiftAttrSrc, CSiftFieldDlTrailer, CSiftScoreRef, CSiftSegHeaderData, CSiftSpoolPool,
    SIFT_ATTR_MAXCOLS, SIFT_MAX_TERM_BYTES, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEGFMT_F21,
};

mod attrs;
mod docs_ffi;
mod sb;
mod terms_ffi;

pub use docs_ffi::{
    sift_rs_r3_segw_add_docs_attrs, sift_rs_r3_segw_attrs, sift_rs_r3_segw_begin,
    sift_rs_r3_segw_captured_attrs, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish_docs,
};
use sb::score_ref_of;
pub use terms_ffi::{
    sift_rs_r3_segw_adopt_fst, sift_rs_r3_segw_adopt_range, sift_rs_r3_segw_begin_range,
    sift_rs_r3_segw_begin_term, sift_rs_r3_segw_end_term, sift_rs_r3_segw_finish,
    sift_rs_r3_segw_range_entry, sift_rs_r3_segw_receive_term,
};

pub(super) const OFFMASK_BYTES: usize = SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * size_of::<u64>();

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftAttrInput {
    pub(super) rows: *mut c_void,
    pub(super) lo: i64,
    pub(super) hi: i64,
    pub(super) unknown: bool,
}

/// Opaque segment writer struct (replaces `struct SiftSegmentWriter` of `src/bm25/writer.c`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftSegmentWriter {
    pub(super) wt: *mut c_void,
    pub(super) seg_gen: u64,
    pub(super) mcxt: *mut c_void,
    pub(super) sw: *mut c_void,
    pub(super) rf: CSiftScoreRef,
    pub(super) progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    pub(super) progress_arg: *mut c_void,
    pub(super) reported_docs: u64,
    pub(super) ndocs: u64,
    pub(super) sum_dl: u64,
    pub(super) last: u64,
    pub(super) positions: bool,
    pub(super) spool_bytes: usize,
    pub(super) sb: u32,
    pub(super) sb_ndocs: u32,
    pub(super) sb_maxdl: u16,
    pub(super) pagemask: [u64; SIFT_PAGEMASK_WORDS],
    pub(super) maxoff: [u16; SIFT_SB_PAGES],
    pub(super) offmask: *mut u64,
    pub(super) rowstart: [u32; SIFT_SB_PAGES],
    pub(super) nslots: u32,
    pub(super) slotcap: u32,
    pub(super) dl: *mut u16,
    pub(super) sbdir: *mut c_void,
    pub(super) nsb: u32,
    pub(super) fmt: u8,
    pub(super) liverows: *mut c_void,
    pub(super) reg: *mut c_void,
    pub(super) attr: CSiftAttrSrc,
    pub(super) pool: CSiftSpoolPool,
    pub(super) arena: *mut c_void,
    pub(super) ain: [CSiftAttrInput; SIFT_ATTR_MAXCOLS],
    pub(super) arecs: [*mut c_void; SIFT_ATTR_MAXCOLS],
    pub(super) adir: *mut c_void,
    pub(super) nf: c_int,
    pub(super) fdl: *mut u16,
    pub(super) frecs: *mut c_void,
    pub(super) frec_len: u64,
    pub(super) fdir: *mut c_void,
    pub(super) ft: CSiftFieldDlTrailer,
    pub(super) pw: *mut c_void,
    pub(super) dw: *mut c_void,
    pub(super) term: [u8; SIFT_MAX_TERM_BYTES],
    pub(super) termlen: c_int,
    pub(super) emit:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    pub(super) emit_arg: *mut c_void,
    pub(super) postings: u64,
    pub(super) ent: *mut c_void,
    pub(super) nterms: u64,
    pub(super) external_fst: bool,
    pub(super) hdr: CSiftSegHeaderData,
}

/* ---- Direct C-ABI exports (infallible) ---- */

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_track(
    w: *mut CSiftSegmentWriter,
    progress: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    arg: *mut c_void,
) {
    // SAFETY: caller provides valid `w`.
    unsafe {
        (*w).progress = progress;
        (*w).progress_arg = arg;
    }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_spool(w: *mut CSiftSegmentWriter, term_bytes: usize) {
    // SAFETY: caller provides valid `w`.
    unsafe {
        (*w).spool_bytes = term_bytes;
    }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_use_arena(w: *mut CSiftSegmentWriter, arena: *mut c_void) {
    // SAFETY: caller provides valid `w`.
    unsafe {
        (*w).arena = arena;
    }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_score_ref(w: *const CSiftSegmentWriter) -> CSiftScoreRef {
    // SAFETY: caller provides valid `w`.
    unsafe { score_ref_of(&*w) }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_range_terms(w: *const CSiftSegmentWriter) -> u64 {
    // SAFETY: caller provides valid `w`.
    unsafe { (*w).nterms }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_range_postings(w: *const CSiftSegmentWriter) -> u64 {
    // SAFETY: caller provides valid `w`.
    unsafe { (*w).postings }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segw_external_fst(w: *mut CSiftSegmentWriter) {
    // SAFETY: caller provides valid `w`.
    unsafe {
        if (*w).fmt >= SIFT_SEGFMT_F21 {
            (*w).external_fst = true;
        }
    }
}
