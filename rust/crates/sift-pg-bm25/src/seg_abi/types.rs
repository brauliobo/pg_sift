//! `#[repr(C)]` segment ABI structures for `bm25`.

use core::ffi::{c_int, c_void};
use sift_abi::ffi::{CSiftExtent, CSiftSectionRef};

use crate::{SiftSegEntry, SiftTermInfo};
use sift_pg_core::bm25::simd::SiftGrp;

use super::{
    SIFT_ATTR_MAXCOLS, SIFT_BLK_PAGES, SIFT_DIRTY_WINDOW, SIFT_MAX_BM25_FIELDS, SIFT_MAX_FIELDS,
    SIFT_NSECTIONS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SR_PINS,
};

#[cfg(feature = "host-embed")]
pub type CBuffer = *mut c_void;
#[cfg(not(feature = "host-embed"))]
pub type CBuffer = i32;

pub use sift_abi::ffi::CItemPointerData;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSegHeaderData {
    pub seg_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nterms: u64,
    pub avgdl_ref: f32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub live_first: u32,
    pub live_npages: u32,
    pub dictroot_n: u32,
    pub dictroot_off: u64,
    pub sections: [CSiftSectionRef; SIFT_NSECTIONS],
    pub nextents: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScoreRef {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub avgdl_ref: [f32; SIFT_MAX_FIELDS],
}

pub use sift_pg_base::abi::engine::CSiftSpoolPool;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDocSBRef {
    pub sb: u32,
    pub ndocs: u32,
    pub off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAttrRef {
    pub off: u64,
    pub len: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAttrColHdr {
    pub base: i64,
    pub unk: u64,
    pub reserved: u32,
    pub width: u8,
    pub flags: u8,
    pub pad: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAttrDirEntry {
    pub rf: CSiftAttrRef,
    pub zone: CSiftAttrColHdr,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFieldDlRef {
    pub off: u64,
    pub len: u32,
    pub dlcode: u8,
    pub pad: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFieldDlTrailer {
    pub magic: u32,
    pub nfields: u32,
    pub fdir_off: u64,
    pub sum_dl: [u64; SIFT_MAX_BM25_FIELDS],
    pub ndocs_nz: [u64; SIFT_MAX_BM25_FIELDS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAttrSrc {
    pub ncols: c_int,
    pub intlike: [bool; SIFT_ATTR_MAXCOLS],
    pub fetch: Option<unsafe extern "C" fn(*mut c_void, u32, *const u16, c_int, *mut i64, *mut u8)>,
    pub arg: *mut c_void,
    pub close: Option<unsafe extern "C" fn(*mut c_void)>,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAttrTest {
    pub col: c_int,
    pub op: c_int,
    pub v: i64,
    pub set: *const i64,
    pub nset: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAttrBlock {
    pub base: i64,
    pub unk: u64,
    pub width: c_int,
    pub norows: bool,
    pub row: [*const u8; SIFT_BLK_PAGES],
    pub nslots: [c_int; SIFT_BLK_PAGES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStreamReader {
    pub index: *mut sift_abi::HostRel,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub extents: *const CSiftExtent,
    pub nextents: c_int,
    pub seg_gen: u64,
    pub buf: CBuffer,
    pub blkno: u32,
    pub locked: bool,
    pub pin: [CBuffer; SIFT_SR_PINS],
    pub pin_blk: [u32; SIFT_SR_PINS],
    pub cur: c_int,
    pub npages: u32,
    pub pagestart: *mut u32,
    pub stream: *mut c_void,
    pub ahead: *mut c_void,
    pub ahead_arg: *mut c_void,
    pub cold: bool,
    pub slow: c_int,
    pub pf_cur: c_int,
    pub pf_limit: u32,
    pub pf_page: u32,
    pub pf_end: u32,
    pub pf_buf: CBuffer,
    pub pf_buf_page: u32,
    pub ra: u32,
    pub miss_page: i64,
    pub bas: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSegment {
    pub index: *mut sift_abi::HostRel,
    pub entry: SiftSegEntry,
    pub hdr: *mut CSiftSegHeaderData,
    pub sr: CSiftStreamReader,
    pub dict: *mut c_void,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub docmap: *mut CDocMap,
    pub live: *mut c_void,
    pub l2: *mut CLive2,
    pub first_live: u64,
    pub fmt: u8,
    pub uncached: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDocChunk {
    pub sb: u32,
    pub ndocs: u32,
    pub pagemask: [u64; SIFT_PAGEMASK_WORDS],
    pub rank_base: u64,
    pub dirty: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDocIndex {
    pub before: [u32; SIFT_SB_PAGES],
    pub maskidx: [u8; SIFT_SB_PAGES],
    pub rows: [*const u8; SIFT_SB_PAGES],
    pub rowlen: [u16; SIFT_SB_PAGES],
    pub xoff: [u32; SIFT_SB_PAGES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDocMap {
    pub dir: *mut CSiftDocSBRef,
    pub rank_base: *mut u64,
    pub nsb: u32,
    pub dir_first: u32,
    pub rank_step: u32,
    pub rank_at: u32,
    pub rank: u64,
    pub dirty_first: u32,
    pub dirty: [u8; SIFT_DIRTY_WINDOW as usize],
    pub current: CSiftDocSBRef,
    pub dir_off: u64,
    pub recs_end: u64,
    pub ncols: u32,
    pub ft: *mut CSiftFieldDlTrailer,
    pub fxdl: [*mut u16; SIFT_MAX_FIELDS],
    pub fxcap: [usize; SIFT_MAX_FIELDS],
    pub fxsb: [i64; SIFT_MAX_FIELDS],
    pub xslots: u32,
    pub frec: *mut u8,
    pub freccap: usize,
    pub azones: bool,
    pub adir: *const u8,
    pub atmp: CSiftAttrDirEntry,
    pub areads: c_int,
    pub acur: [i64; SIFT_ATTR_MAXCOLS],
    pub arec: [*mut u8; SIFT_ATTR_MAXCOLS],
    pub arecap: [usize; SIFT_ATTR_MAXCOLS],
    pub ahdr: [CSiftAttrColHdr; SIFT_ATTR_MAXCOLS],
    pub arow: [*mut u32; SIFT_ATTR_MAXCOLS],
    pub cur: i64,
    pub rec: *mut u8,
    pub reccap: usize,
    pub reclen: u64,
    pub pagemask: [u64; SIFT_PAGEMASK_WORDS],
    pub np: c_int,
    pub nwmax: c_int,
    pub om: *mut u64,
    pub row0: *const u8,
    pub dlcode: c_int,
    pub indexed: bool,
    pub ix: *mut CDocIndex,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub xdl: *mut u16,
    pub xcap: usize,
    pub xdone: [u64; SIFT_PAGEMASK_WORDS],
    pub live_ok: bool,
    pub live_sb: u32,
    pub live_bits: *mut u8,
    pub live_cap: usize,
    pub live_om_ok: bool,
    pub live_om: *mut u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2HeaderData {
    pub nsb: u32,
    pub ndead: u32,
    pub dead_dl: u64,
    pub nslots: u32,
    pub tbl_ndead: u32,
    pub reg_off: u64,
    pub rows_off: u64,
    pub tbl_off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2RegionData {
    pub w: u32,
    pub np: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2RegionRef {
    pub after: u32,
    pub end: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLive {
    pub index: *mut sift_abi::HostRel,
    pub seg_gen: u64,
    pub first: u32,
    pub npages: u32,
    pub nsb: u32,
    pub nbits: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2Dead {
    pub dl: u64,
    pub fdl: [u64; SIFT_MAX_FIELDS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLive2 {
    pub h: CSiftLive2HeaderData,
    pub rok: bool,
    pub rsb: u32,
    pub rstart: u64,
    pub rcap: usize,
    pub rbuf: *mut u8,
    pub grp: SiftGrp,
    pub bounds_loaded: bool,
    pub nbounds: u32,
    pub bounds: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSBDocSlots {
    pub base: [u32; SIFT_PAGEMASK_WORDS + 1],
    pub start: [u16; SIFT_SB_PAGES + 1],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSBDocs {
    pub dc: *mut CDocCache,
    pub collision: *mut CSBDocs,
    pub sb: u32,
    pub dl: *mut u8,
    pub dead: *mut u8,
    pub bits: u8,
    pub slots: CSBDocSlots,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDocSet {
    pub used: usize,
    pub budget: usize,
    pub entries: *mut sift_abi::HostMemCtx,
    pub share: *mut u8,
    pub buckets: *mut *mut CSBDocs,
    pub nbuckets: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDocCache {
    pub seg: *mut CSiftSegment,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub own: CDocSet,
    pub set: *mut CDocSet,
    pub spare: *mut CSBDocs,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSegSink {
    pub docs: Option<unsafe extern "C" fn(*mut c_void, *const u64, *const u16, *const u16, c_int)>,
    pub term: Option<unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo)>,
    pub postings: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const u64,
            *const u8,
            *const u16,
            *const u8,
            *const u32,
            c_int,
        ),
    >,
    pub field_posting_dl: bool,
}
