use super::host::pg_mcxt_delete;
use super::seg_abi::{
    CDocIndex, CDocMap, CLive2, CSiftDocChunk, CSiftDocSBRef, CSiftSegment, SIFT_DOCDIR_RANKS, SIFT_DOCDIR_WINDOW,
    SIFT_MAX_FIELDS, SIFT_SB_PAGES,
};
use crate::SiftTermInfo;
use crate::pos_api::CSiftPosReader;
use crate::posting_api::CSiftPostingCursor;
use crate::seg_abi::OffsetMask;
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::BLCKSZ;
use sift_pg_core::bm25::simd::SiftGrp;
mod cursor;
mod doccache;
mod stream;
pub(crate) use cursor::open_cursor;
pub use cursor::sift_rs_r3_seg_live_stats;
use cursor::term_close;
use doccache::CSBDocs;
pub(crate) use doccache::{DocSet, Spare};
pub(crate) use stream::open_pool;
pub(crate) use stream::{SegmentSink, stream_segment};
pub(super) const DOCSET_MAX_RESERVE: usize = 16 << 20;
pub(super) const STREAM_POSTINGS: u32 = crate::consts::SIFT_GRP_MAXTIDS as u32;
pub(super) const STREAM_POS_KEEP: usize = 128 * 1024;
pub(super) const STREAM_SLICE_PAGES: usize = 32;
pub(super) const STREAM_SLICES: usize = SIFT_SB_PAGES.div_ceil(STREAM_SLICE_PAGES);
pub(super) const LIVE_GROUP_BYTES: usize = SIFT_SB_PAGES * 64;
use core::cell::RefCell;
use core::mem::MaybeUninit;
use sift_abi::HostMemCtx;
#[derive(Debug)]
struct StreamWork<'a> {
    cxt: &'a HostMemCtx,
    tcxt: &'a HostMemCtx,
    next: Option<&'a mut StreamWork<'a>>,
    tids: &'a mut [MaybeUninit<u64>],
    gtf: &'a mut [u8],
    keys: &'a mut [u64],
    tf: &'a mut [u8],
    dl: &'a mut [u16],
    plen: &'a mut [u32],
    pos: &'a mut [u8],
}
#[derive(Debug)]
pub(crate) struct Readers<'a> {
    cxt: &'a HostMemCtx,
    docs: DocSet,
    free: Option<&'a mut StreamWork<'a>>,
    made: c_int,
    want: c_int,
}
#[repr(C)]
#[derive(Debug)]
pub(super) struct CStream {
    pub(super) seg: *mut CSiftSegment,
    pub(super) dirty: bool,
    pub(super) field: c_int,
    pub(super) nf: c_int,
    pub(super) legacy: crate::posting::PostingSlice<u16>,
    pub(super) n: u32,
    pub(super) poslen: usize,
}
sift_pg_base::from_zeros!(CStream);
#[derive(Debug)]
pub struct CSiftSegCursor<'a> {
    work: Option<&'a mut StreamWork<'a>>,
    pub(super) s: CStream,
    pub(super) spare: Spare,
    pub(super) cxt: *mut sift_abi::HostMemCtx,
    pool: Option<&'a RefCell<Readers<'a>>>,
    pub(super) next_sb: u32,
    pub(super) docs_started: bool,
    pub(super) ch: CSiftDocChunk,
    pub(super) page: c_int,
    pub(super) wd: c_int,
    pub(super) live: OffsetMask,
    pub(super) row: *const u16,
    pub(super) m: u64,
    pub(super) fdl: [u16; SIFT_MAX_FIELDS],
    pub(super) dit: *mut crate::dict::DictIter,
    pub(super) found: SiftTermInfo,
    pub(super) pc: *mut CSiftPostingCursor,
    pub(super) pr: *mut CSiftPosReader,
    pub(super) group: SiftGrp,
    pub(super) w: c_int,
    pub(super) rank: u32,
    pub(super) ri: u32,
    pub(super) group_rank: u32,
}
pub fn sift_seg_cursor_nfields(c: &CSiftSegCursor<'_>) -> c_int {
    c.s.nf
}
pub unsafe fn sift_seg_cursor_close(c: &mut CSiftSegCursor<'_>) {
    unsafe {
        term_close(c);
        pg_mcxt_delete(c.cxt.as_ref());
    }
}
pub fn sift_seg_input_bytes() -> usize {
    size_of::<CSiftSegment>()
        + BLCKSZ
        + size_of::<CDocMap>()
        + (SIFT_DOCDIR_WINDOW as usize) * size_of::<CSiftDocSBRef>()
        + (SIFT_DOCDIR_RANKS as usize) * size_of::<u64>()
        + size_of::<CLive2>()
        + size_of::<CSiftSegCursor<'_>>()
        + size_of::<CSBDocs>()
        + BLCKSZ
}
pub fn sift_seg_term_bytes() -> usize {
    size_of::<StreamWork<'_>>()
        + LIVE_GROUP_BYTES
        + BLCKSZ
        + 256 * (size_of::<u64>() + size_of::<u64>() + 1 + size_of::<u16>() + size_of::<u32>())
}
pub fn sift_seg_sb_bytes() -> usize {
    size_of::<CDocIndex>() + 2 * SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * size_of::<u64>() + 3 * BLCKSZ
}
