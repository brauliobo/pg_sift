//! Portable Rust replacement for `src/bm25/livestream.c` (deleted).
//!
//! Provides the bounded SB doc-length/liveness cache (`DocCache`, `SBDocs`),
//! streaming segment export (`sift_seg_stream`), cursor-based live segment merge
//! reader (`SiftSegCursor`, `SiftSegReaders`), and memory budget formulas across
//! PostgreSQL, SQLite, and MariaDB.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::BLCKSZ;

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::SiftTermInfo;

use super::host::{r3_host_mcxt_delete, r3_host_pfree};
use super::seg_abi::{
    CDocCache, CDocIndex, CDocMap, CDocSet, CLive2, CSBDocs, CSiftDocChunk, CSiftDocSBRef,
    CSiftSegSink, CSiftSegment, SIFT_DOCDIR_RANKS, SIFT_DOCDIR_WINDOW, SIFT_MAX_FIELDS,
    SIFT_SB_PAGES,
};

mod cursor;
mod doccache;
mod stream;

use cursor::term_close;
pub use cursor::{
    sift_rs_r3_seg_cursor, sift_rs_r3_seg_cursor_doc, sift_rs_r3_seg_cursor_posting,
    sift_rs_r3_seg_cursor_term, sift_rs_r3_seg_live_stats,
};
pub use doccache::{sift_rs_r3_doccache_init, sift_rs_r3_sbdocs_get, sift_rs_r3_sbdocs_raw};
pub use stream::{sift_rs_r3_seg_readers, sift_rs_r3_seg_stream};

pub(super) const DOCSET_MAX_RESERVE: usize = 16 << 20;
pub(super) const STREAM_POSTINGS: u32 = (SIFT_SB_PAGES * 291) as u32;
pub(super) const STREAM_POS_KEEP: usize = 128 * 1024;
pub(super) const STREAM_SLICE_PAGES: usize = 32;
pub(super) const STREAM_SLICES: usize = SIFT_SB_PAGES / STREAM_SLICE_PAGES;
pub(super) const SIFT_GRP_BYTES: usize = SIFT_SB_PAGES * 64;

#[repr(C)]
#[derive(Debug)]
pub(super) struct CStreamWork {
    pub(super) cxt: *mut c_void,
    pub(super) tcxt: *mut c_void,
    pub(super) next: *mut CStreamWork,
    pub(super) tids: *mut u64,
    pub(super) gtf: *mut u8,
    pub(super) pcap: u32,
    pub(super) tcap: u32,
    pub(super) gcap: u32,
    pub(super) keys: *mut u64,
    pub(super) tf: *mut u8,
    pub(super) dl: *mut u16,
    pub(super) plen: *mut u32,
    pub(super) pos: *mut u8,
    pub(super) poscap: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftSegReaders {
    pub(super) cxt: *mut c_void,
    pub(super) docs: CDocSet,
    pub(super) free: *mut CStreamWork,
    pub(super) made: c_int,
    pub(super) want: c_int,
}

#[repr(C)]
#[derive(Debug)]
pub(super) struct CStream {
    pub(super) seg: *mut CSiftSegment,
    pub(super) sink: *const CSiftSegSink,
    pub(super) arg: *mut c_void,
    pub(super) dc: CDocCache,
    pub(super) w: *mut CStreamWork,
    pub(super) dirty: bool,
    pub(super) streaming: bool,
    pub(super) field: c_int,
    pub(super) nf: c_int,
    pub(super) legacy: *mut u16,
    pub(super) n: u32,
    pub(super) poslen: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftSegCursor {
    pub(super) s: CStream,
    pub(super) cxt: *mut c_void,
    pub(super) pool: *mut CSiftSegReaders,
    pub(super) next_sb: u32,
    pub(super) docs_started: bool,
    pub(super) ch: CSiftDocChunk,
    pub(super) page: c_int,
    pub(super) wd: c_int,
    pub(super) live: [u64; SIFT_OFFMASK_WORDS],
    pub(super) row: *const u16,
    pub(super) m: u64,
    pub(super) fdl: [u16; SIFT_MAX_FIELDS],
    pub(super) dit: *mut c_void,
    pub(super) found: SiftTermInfo,
    pub(super) pc: *mut c_void,
    pub(super) pr: *mut c_void,
    pub(super) g: *const SiftGrp,
    pub(super) w: c_int,
    pub(super) rank: u32,
    pub(super) ri: u32,
    pub(super) group_rank: u32,
}

/* ---- Direct infallible C-ABI exports ---- */

/// Exported directly as `doccache_release`.
///
/// # Safety
/// `dc` must be valid.
pub unsafe extern "C" fn doccache_release(dc: *mut CDocCache) {
    // SAFETY: caller provides valid `dc`.
    unsafe {
        if !(*dc).spare.is_null() {
            r3_host_pfree((*dc).spare.cast());
            (*dc).spare = ptr::null_mut();
        }
    }
}

/// Exported directly as `sift_seg_cursor_nfields`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor_nfields(c: *const CSiftSegCursor) -> c_int {
    // SAFETY: caller provides valid `c`.
    unsafe { (*c).s.nf }
}

/// Exported directly as `sift_seg_cursor_close`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_cursor_close(c: *mut CSiftSegCursor) {
    // SAFETY: caller provides valid `c`.
    unsafe {
        term_close(&mut *c);
        r3_host_mcxt_delete((*c).cxt);
    }
}

/// Exported directly as `sift_seg_input_bytes`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_seg_input_bytes() -> usize {
    size_of::<CSiftSegment>()
        + BLCKSZ
        + size_of::<CDocMap>()
        + (SIFT_DOCDIR_WINDOW as usize) * size_of::<CSiftDocSBRef>()
        + (SIFT_DOCDIR_RANKS as usize) * size_of::<u64>()
        + size_of::<CLive2>()
        + size_of::<CSiftSegCursor>()
        + size_of::<CSBDocs>()
        + BLCKSZ
}

/// Exported directly as `sift_seg_term_bytes`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_seg_term_bytes() -> usize {
    size_of::<CStreamWork>()
        + SIFT_GRP_BYTES
        + BLCKSZ
        + 256 * (size_of::<u64>() + size_of::<u64>() + 1 + size_of::<u16>() + size_of::<u32>())
}

/// Exported directly as `sift_seg_sb_bytes`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_seg_sb_bytes() -> usize {
    size_of::<CDocIndex>() + 2 * SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * size_of::<u64>() + 3 * BLCKSZ
}
