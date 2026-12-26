//! Live C-ABI cutover for `src/col/f1/scan/*` (16 C files).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftCDictC, SiftColDictC, SiftColValueC};
use crate::f1::core::SIFT_PAGEMASK_WORDS;
use crate::f1::core::SIFT_SB_PAGES;
use crate::f1::core::SiftCChunkC;
use crate::f1::core::SiftCUnitViewC;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::SiftColBatchC;
use crate::f1::core::ctest::{SiftCTestC, SiftColPredC};
use crate::f1::core::misc_state::SiftKeyRangeC;
use crate::f1::pagg::types::SiftCHistDimC;
use crate::f1::wbuf::SiftSegEntryC;

pub mod filter;
pub mod ggroups_gfree;
pub mod gmem;
pub mod gorder;
pub(crate) mod hooks_direct;
pub(crate) mod hooks_direct_ext;
pub(crate) mod pg_ext_rs;
pub(crate) mod pg_ext_vet;
pub mod point_scope;
pub mod prune;
pub mod prune_point;
pub mod read;
pub mod source;
pub mod unit;
pub mod view_mem;

pub const COLO_TABLE: u32 = 0x8000;
pub const SIFT_COLO_NOWBUF: u32 = 1;
pub const SIFT_COLO_NOCHECKS: u32 = 2;
pub const SIFT_COLO_SNAP_HELD: u32 = 4;
pub use crate::f1::consts::SIFT_COLO_NOACL;
pub use crate::f1::consts::SIFT_COLO_POINTS;
pub const SIFT_COLO_POINT_TIDS: u32 = 32;
pub use crate::f1::consts::SIFT_COLO_POINT_ROWS;
pub const SIFT_COLO_POINT_LAZY: u32 = 128;
pub const SIFT_COLO_SCOPE: u32 = 256;

pub const MEM_ID_FLAG: u64 = 1u64 << 63;
pub const INL_ID_FLAG: u64 = 1u64 << 62;
pub const COL_TEST_CACHE: usize = 16;
pub const SIFT_GORD_PIN_MAX: usize = 16;
pub use crate::f1::consts::SIFT_SUPER_MAX_FAN;
pub use crate::f1::consts::SIFT_SUPER_MIN_FAN;
pub use crate::table::col::gorder_read::SIFT_CGORD_ROWS;
pub const SIFT_BLK_PAGES: usize = 16;
pub const SIFT_CKEYED_BATCH: usize = 64;

pub const SIFT_CPOINT_MAX_KEYS: c_int = 65536;
pub const SIFT_CPOINT_MIN_KEYS: c_int = 64;
pub const SIFT_CPOINT_MAX_RANGE: u64 = 64;
pub const SIFT_CPOINT_DENSE_ROWS: f64 = 4096.0;
pub const SIFT_CPOINT_DENSE_SHARE: f64 = 64.0;
pub const SIFT_CPOINT_UNIT_KEYS: u64 = 16;
pub const SIFT_CPOINT_CHUNK_MIN: u32 = 65;
pub use crate::f1::consts::SIFT_CPOINT_TID_MAXOFF;
pub const SIFT_CORDER_MAX_ROWS: u32 = 16384;
pub const SIFT_CORDER_MAX_KEYS: u32 = 512;
pub const SIFT_CWBUF_LOOKUP_MAX: c_int = 65536;
pub use crate::f1::consts::SIFT_CUNIT_UNKNOWN;

pub use crate::f1::consts::SIFT_CT_ISNULL;
pub use crate::f1::consts::SIFT_CT_LUT;
pub use crate::f1::consts::SIFT_CT_NONE;
pub use crate::f1::consts::SIFT_CT_NONNULL;
pub use crate::f1::consts::SIFT_CT_NRANGE;
pub use crate::f1::consts::SIFT_CT_NSET;
pub use crate::f1::consts::SIFT_CT_RANGE;
pub use crate::f1::consts::SIFT_CT_SET;

pub use crate::abi::consts::SIFT_SEG_SCOPE;
pub use crate::f1::consts::SIFT_COL_META_FLAG;
pub use crate::f1::consts::SIFT_COLENC_CC;
pub use crate::f1::consts::SIFT_COLENC_ISTR;
pub use crate::f1::consts::SIFT_COLZ_NOSUM;
pub use sift_abi::col::SIFT_COLOP_CONTAINS;
pub use sift_abi::col::SIFT_COLOP_PREFIX;
pub use sift_abi::col::SIFT_COLOP_SUFFIX;
pub const COL_MARK_ROW_PRICE: f64 = 320.0;
pub const COL_DV_UNIT_PRICE: f64 = 2000.0;
pub const COL_DV_ROW_PRICE: f64 = 80.0;

/// # Safety
/// `bits` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn bit_test(bits: *const u64, r: u32) -> bool {
    if bits.is_null() {
        return false;
    }
    // SAFETY: `bits` covers `r`.
    unsafe { (((*bits.add((r >> 6) as usize)) >> (r & 63)) & 1) != 0 }
}

/// # Safety
/// `bits` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn bit_set(bits: *mut u64, r: u32) {
    // SAFETY: `bits` covers `r`.
    unsafe { *bits.add((r >> 6) as usize) |= 1u64 << (r & 63) };
}

/// # Safety
/// `bits` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn bit_clear(bits: *mut u64, r: u32) {
    // SAFETY: `bits` covers `r`.
    unsafe { *bits.add((r >> 6) as usize) &= !(1u64 << (r & 63)) };
}

/// # Safety
/// `bits` must be valid per the C-ABI contract.
#[inline]
pub unsafe fn set_ones(bits: *mut u64, n: u32) {
    let full = (n / 64) as usize;
    // SAFETY: `bits` covers `n` bits.
    unsafe {
        if full > 0 {
            core::ptr::write_bytes(bits, 0xFF, full);
        }
        let rem = n % 64;
        if rem != 0 {
            *bits.add(full) = (1u64 << rem) - 1;
        }
    }
}

/// C-ABI mirror of `SiftCGOrdCuts` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdCutsC {
    pub lo: u32,
    pub hi: u32,
    pub lo_cut: bool,
    pub hi_cut: bool,
    pub null_cut: bool,
}

/// C-ABI mirror of `SiftCGOrdWant` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdWantC {
    pub rows: u32,
    pub desc: bool,
    pub pad_5: u8,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub bygroup: bool,
    pub pad_25: [u8; 7],
}

pub use crate::f1::abi::bm::SiftColSBRefC;

/// C-ABI mirror of `GExact` (48 bytes on default sb-shift).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GExactC {
    pub state: u8,
    pub ndead: u32,
    pub dead: *mut u64,
    pub av: [u64; SIFT_PAGEMASK_WORDS],
}

/// C-ABI mirror of `ColCursor` (280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColCursorC {
    pub seg: *mut c_void,
    pub keep: *mut u64,
    pub setcut: *mut u64,
    pub ckeep: *mut u64,
    pub csetcut: *mut u64,
    pub cdone: *mut u64,
    pub cgen: u32,
    pub cseg: *const c_void,
    pub cseg_gen: u64,
    pub cur: u32,
    pub end: u32,
    pub nosuper_to: u32,
    pub src: *mut c_void,
    pub ahead: u32,
    pub ahead_end: u32,
    pub ahead_skip: bool,
    pub prow: *mut u32,
    pub nprow: u32,
    pub ppred: c_int,
    pub ptids: bool,
    pub gends: bool,
    pub gwin: [u32; 4],
    pub gcuts: SiftCGOrdCutsC,
    pub gfree: bool,
    pub gclean: i8,
    pub gexact: *mut GExactC,
    pub rhint: u32,
    pub prun: u32,
    pub others: bool,
    pub ptidv: *mut u64,
    pub nptidv: u32,
    pub pc_gen: u64,
    pub pc_col: c_int,
    pub pc_nkeys: c_int,
    pub pc_keys: *mut i64,
    pub pc_tids: *mut u64,
    pub pc_n: u32,
    pub pc_keep: *mut u64,
    pub ps: *mut c_void,
    pub pkept: *mut u64,
    pub ppend: *mut u64,
}

/// C-ABI mirror of `ColMem` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColMemC {
    pub b: *mut SiftColBatchC,
    pub id: u32,
    pub lane: bool,
    pub xstamp: u32,
    pub roots: bool,
}

/// C-ABI mirror of `ColGroup` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColGroupC {
    pub ready: bool,
    pub nelems: u32,
    pub counts: *mut u32,
    pub eoff: *mut u32,
    pub parent: *mut u32,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub selgen: u32,
    pub selne: u32,
    pub selpos: *mut u32,
    pub seloff: *mut u32,
}

/// C-ABI mirror of `ColSelCache` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColSelCacheC {
    pub gen_id: u32,
    pub n: u32,
    pub count: u32,
    pub bits: *mut u64,
    pub idx: *mut u32,
}

/// C-ABI mirror of `ColInline` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColInlineC {
    pub dict: *mut SiftCDictC,
    pub chunk: SiftCChunkC,
    pub id: u64,
    pub have: *mut u64,
}

/// C-ABI mirror of `ColUnit.run` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColUnitRunC {
    pub col: c_int,
    pub known: bool,
    pub found: bool,
    pub r_raw: [u8; 20],
    pub at: u64,
}

/// C-ABI mirror of `ColUnit` (776 bytes on default sb-shift).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColUnitC {
    pub src: *mut c_void,
    pub seg: *mut c_void,
    pub u: u32,
    pub nsu: u32,
    pub sb: u32,
    pub memid: u32,
    pub loaded: *mut u8,
    pub istr: *mut ColInlineC,
    pub batch: *mut SiftColBatchC,
    pub v: SiftCUnitViewC,
    pub mzones: *mut SiftCZoneC,
    pub dict_lazy: bool,
    pub prow: *const u32,
    pub nprow: u32,
    pub ppred: c_int,
    pub ptid: *const u64,
    pub nptid: u32,
    pub lane: bool,
    pub xstamp: u32,
    pub roots: bool,
    pub clean: bool,
    pub clean_ready: bool,
    pub net_dead: u32,
    pub live: *mut u64,
    pub keys: *mut u64,
    pub sparse: u8,
    pub av_ready: bool,
    pub av: [u64; SIFT_PAGEMASK_WORDS],
    pub avvm_ready: bool,
    pub avvm: [u64; SIFT_PAGEMASK_WORDS],
    pub avk: *mut u64,
    pub marked: bool,
    pub grp: *mut ColGroupC,
    pub selc: ColSelCacheC,
    pub run: ColUnitRunC,
}

/// C-ABI mirror of `ColTest` (192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColTestC {
    pub seg: *const c_void,
    pub pred: SiftColPredC,
    pub vals: *mut SiftColValueC,
    pub t: SiftCTestC,
}

/// C-ABI mirror of `PruneRange` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PruneRangeC {
    pub ulo: u32,
    pub uhi: u32,
    pub setcut: *mut u64,
    pub top: *mut ColCursorC,
}

/// C-ABI mirror of `SiftColVisibility` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColVisibilityC {
    pub sb_mask: *const c_void,
    pub filter_page: *const c_void,
    pub counters: *const c_void,
    pub arg: *mut c_void,
    pub stream: *const c_void,
}

/// C-ABI mirror of `SiftColRange` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColRangeC {
    pub is_str: bool,
    pub lo: i64,
    pub hi: i64,
    pub slo: *const c_char,
    pub shi: *const c_char,
    pub slolen: u32,
    pub shilen: u32,
    pub slo_excl: bool,
    pub shi_excl: bool,
    pub collid: u32,
}

/// C-ABI mirror of `SiftColZoneTest` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColZoneTestC {
    pub col: c_int,
    pub lo: i64,
    pub hi: i64,
    pub nvals: c_int,
    pub vals: [i64; 16],
}

/// C-ABI mirror of `SiftColGroupPred` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColGroupPredC {
    pub group: c_int,
    pub npreds: c_int,
    pub preds: *const SiftColPredC,
    pub negate: bool,
}

/// C-ABI mirror of `GOrdPair` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct GOrdPairC {
    pub key: i64,
    pub tid: u64,
}

/// C-ABI mirror of `GOrdText` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GOrdTextC {
    pub s: *const c_char,
    pub len: u32,
    pub tid: u64,
}

/// C-ABI mirror of `GFreeTok` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GFreeTokC {
    pub seg_gen: u64,
    pub live: u64,
}

/// C-ABI mirror of `ColGOrdMem` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColGOrdMemC {
    pub leaf: c_int,
    pub gleaf: c_int,
    pub gval: i64,
    pub n: u32,
    pub nvals: u32,
    pub key: *mut i64,
    pub tid: *mut u64,
    pub raw: *mut GOrdPairC,
    pub bstart: *mut u32,
    pub bdone: *mut bool,
    pub nb: u32,
    pub shift: c_int,
    pub kmin: i64,
    pub collid: u32,
    pub str_arr: *mut *const c_char,
    pub len: *mut u32,
    pub ent: *mut GOrdTextC,
    pub bytes: bool,
    pub plen: u32,
    pub pre: *const c_char,
    pub own: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftColCounters` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColCountersFullC {
    pub segments: u64,
    pub wbuf_rows: u64,
    pub dirty_rows: u64,
    pub units: u64,
    pub units_pruned: u64,
    pub units_set: u64,
    pub rows_scanned: u64,
    pub point_units: u64,
    pub point_rows: u64,
    pub run_windows: u64,
    pub rows_vetted: u64,
    pub rows_log: u64,
    pub heap_pages: u64,
    pub bytes_decoded: u64,
    pub tests_made: u64,
    pub simd: c_int,
    pub pad_124: u32,
}

/// C-ABI mirror of `SiftColDvUnit` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColDvUnitC {
    pub ndead: u32,
    pub bits: *const u64,
}

// Verified offsets into `SiftColSource` (5,288 bytes).
pub const CS_OFF_HEAP: usize = 0;
pub const CS_OFF_INDEX: usize = 8;
pub const CS_OFF_MCXT: usize = 16;
pub const CS_OFF_ARENA: usize = 24;
pub const CS_OFF_SCAN: usize = 32;
pub const CS_OFF_SNAP: usize = 40;
pub const CS_OFF_FLAGS: usize = 48;
pub const CS_OFF_SCHEMA: usize = 56;
pub const CS_OFF_DIR_CHECKED: usize = 64;
pub const CS_OFF_DIR_CURRENT: usize = 68;
pub const CS_OFF_KEYS: usize = 69;
pub const CS_OFF_DIRBUF: usize = 152;
pub const CS_OFF_VIS: usize = 160;
pub const CS_OFF_VISIBILITY: usize = 320;
pub const CS_OFF_HFLOG: usize = 360;
pub const CS_OFF_HFMEMO: usize = 368;
pub const CS_OFF_HFGEN: usize = 392;
pub const CS_OFF_HFBLOCKS: usize = 400;
pub const CS_OFF_DVOV: usize = 408;
pub const CS_OFF_HF: usize = 416;
pub const CS_OFF_BEGUN: usize = 420;
pub const CS_OFF_SUPER: usize = 421;
pub const CS_OFF_GXCX: usize = 424;
pub const CS_OFF_GCX: usize = 432;
pub const CS_OFF_CHUNK_UNITS: usize = 448;
pub const CS_OFF_UNITS_LOADED: usize = 456;
pub const CS_OFF_PLAN_WANT: usize = 464;
pub const CS_OFF_PLAN_COLD: usize = 472;
pub const CS_OFF_AHEAD_KEPT: usize = 480;
pub const CS_OFF_NSEG: usize = 488;
pub const CS_OFF_SEG: usize = 496;
pub const CS_OFF_CHEAD: usize = 504;
pub const CS_OFF_NCHEAD: usize = 512;
pub const CS_OFF_HVALID: usize = 516;
pub const CS_OFF_HSTALE: usize = 517;
pub const CS_OFF_BOUND: usize = 520;
pub const CS_OFF_BOUND_COL: usize = 528;
pub const CS_OFF_BACK: usize = 532;
pub const CS_OFF_MEM: usize = 536;
pub const CS_OFF_NMEM: usize = 544;
pub const CS_OFF_MEMSEQ: usize = 548;
pub const CS_OFF_CAPMEM: usize = 552;
pub const CS_OFF_MEM_LOADED: usize = 556;
pub const CS_OFF_MEM_PARTIAL: usize = 557;
pub const CS_OFF_MEM_KEYS: usize = 560;
pub const CS_OFF_GB: usize = 584;
pub const CS_OFF_NGB: usize = 592;
pub const CS_OFF_GB_LEAF: usize = 596;
pub const CS_OFF_GB_GLEAF: usize = 600;
pub const CS_OFF_GFSRC: usize = 604;
pub const CS_OFF_GF_LEAF: usize = 608;
pub const CS_OFF_GF_GLEAF: usize = 612;
pub const CS_OFF_GF_N: usize = 616;
pub const CS_OFF_GF_VALS: usize = 624;
pub const CS_OFF_GFMEM: usize = 752;
pub const CS_OFF_WTOK: usize = 880;
pub const CS_OFF_NWTOK: usize = 888;
pub const CS_OFF_ORDER: usize = 896;
pub const CS_OFF_NORDER: usize = 904;
pub const CS_OFF_OCUR: usize = 908;
pub const CS_OFF_HEAP_SBS: usize = 912;
pub const CS_OFF_CU: usize = 920;
const CS_AFTER_CU: usize = CS_OFF_CU + core::mem::size_of::<ColUnitC>();
pub const CS_OFF_UNIT_SEG: usize = CS_AFTER_CU;
pub const CS_OFF_INL_SEQ: usize = CS_AFTER_CU + 8;
pub const CS_OFF_SIGCX: usize = CS_AFTER_CU + 16;
pub const CS_OFF_SIG: usize = CS_AFTER_CU + 24;
pub const CS_OFF_NSIG: usize = CS_AFTER_CU + 32;
pub const CS_OFF_SIGSRC: usize = CS_AFTER_CU + 40;
pub const CS_OFF_SIGTEST: usize = CS_AFTER_CU + 48;
pub const CS_OFF_SIGZONE: usize = CS_AFTER_CU + 56;
pub const CS_OFF_SIG_GEN: usize = CS_AFTER_CU + 64;
pub const CS_OFF_COUNTED: usize = CS_AFTER_CU + 68;
pub const CS_OFF_NTESTS: usize = CS_AFTER_CU + 72;
pub const CS_OFF_TEST_RING: usize = CS_AFTER_CU + 76;
pub const CS_OFF_CNT: usize = CS_AFTER_CU + 80;
pub const CS_OFF_PTID: usize = CS_AFTER_CU + 208;
pub const CS_OFF_PTID_UNSORTED: usize = CS_AFTER_CU + 216;
pub const CS_OFF_NPTID: usize = CS_AFTER_CU + 220;
pub const CS_OFF_CAPPTID: usize = CS_AFTER_CU + 224;
pub const CS_OFF_PSTREAM: usize = CS_AFTER_CU + 228;
pub const CS_OFF_GPIN_LEAF: usize = CS_AFTER_CU + 232;
pub const CS_OFF_GALEAF1: usize = CS_AFTER_CU + 236;
pub const CS_OFF_GPIN_N: usize = CS_AFTER_CU + 240;
pub const CS_OFF_GPIN_VALS: usize = CS_AFTER_CU + 248;
pub const CS_OFF_DIR: usize = CS_AFTER_CU + 376;
pub const CS_OFF_GPER: usize = CS_AFTER_CU + 384;
pub const CS_OFF_GMEM: usize = CS_AFTER_CU + 392;
pub const CS_OFF_TESTS: usize = CS_AFTER_CU + 520;
pub const CS_SIZE: usize = CS_AFTER_CU + 3592;

#[cfg(feature = "sb-shift-3")]
const _: () = {
    assert!(core::mem::size_of::<ColUnitC>() == 456);
    assert!(core::mem::size_of::<GExactC>() == 24);
    assert!(CS_SIZE == 4968);
};
#[cfg(not(feature = "sb-shift-3"))]
const _: () = {
    assert!(core::mem::size_of::<ColUnitC>() == 776);
    assert!(core::mem::size_of::<GExactC>() == 48);
    assert!(CS_SIZE == 5288);
};

// Offsets into `SiftColSegment` (712 bytes)
pub const CSEG_OFF_DV: usize = 0;
pub const CSEG_OFF_INDEX: usize = 8;
pub const CSEG_OFF_ENTRY: usize = 16;
pub const CSEG_OFF_SR: usize = 80;
pub const CSEG_OFF_SCHEMA: usize = 304;
pub const CSEG_OFF_NSB: usize = 312;
pub const CSEG_OFF_SBDIR: usize = 320;

// Offsets into `SiftDirSnapshot`
pub const DIR_OFF_META: usize = 0;
pub const DIR_OFF_VERSION: usize = 704;
pub const DIR_OFF_NSEGS: usize = 708;
pub const DIR_OFF_PARTIAL: usize = 712;
pub const DIR_OFF_SEGS: usize = 736;

// Offsets into `SiftCGOrdBuf`
pub const GORDBUF_OFF_AT: usize = 0;
pub const GORDBUF_OFF_CM: usize = 4;
pub const GORDBUF_OFF_AFROM: usize = 8;
pub const GORDBUF_OFF_AN: usize = 12;
pub const GORDBUF_OFF_ROWS: usize = 20;
pub const GORDBUF_OFF_KFROM: usize = 24;
pub const GORDBUF_OFF_KN: usize = 28;
pub const GORDBUF_OFF_STORED: usize = 32;
pub const GORDBUF_OFF_COMPACT: usize = 33;
pub const GORDBUF_OFF_KEY: usize = 40;
pub const GORDBUF_OFF_ADDR: usize = 8296;

#[inline]
pub const fn sb_pages() -> u32 {
    SIFT_SB_PAGES as u32
}

#[inline]
pub(crate) fn check_status(st: SiftStatus) -> Result<(), SiftStatus> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(st)
    }
}

#[inline]
pub(crate) unsafe fn err_to_status(e: sift_host::SiftError, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `err` is null or a valid `SiftErrBuf`.
    unsafe {
        if let Some(eb) = err.as_mut() {
            e.write_to_buf(eb);
        }
    }
    e.status()
}

#[inline]
pub(crate) unsafe fn alloc_in_try(
    cx: *mut HostMemCtx,
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to `pg_alloc`.
    unsafe {
        match crate::f1::common::pg_alloc_aligned(cx, bytes, 8, false) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(e) => err_to_status(e, err),
        }
    }
}

#[inline]
pub(crate) unsafe fn alloc_zero_in_try(
    cx: *mut HostMemCtx,
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to `pg_alloc`.
    unsafe {
        match crate::f1::common::pg_alloc_aligned(cx, bytes, 8, true) {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(e) => err_to_status(e, err),
        }
    }
}

#[inline]
pub(crate) unsafe fn palloc_try(
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to `alloc_in_try` with null context (CurrentMemoryContext).
    unsafe { alloc_in_try(core::ptr::null_mut(), bytes, out, err) }
}

#[inline]
pub(crate) unsafe fn palloc0_try(
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to `alloc_zero_in_try` with null context.
    unsafe { alloc_zero_in_try(core::ptr::null_mut(), bytes, out, err) }
}

#[inline]
pub(crate) unsafe fn repalloc_try(
    p: *mut c_void,
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to `pg_realloc`.
    unsafe {
        match crate::f1::common::pg_realloc(p, bytes) {
            Ok(np) => {
                *out = np;
                SiftStatus::Ok
            }
            Err(e) => err_to_status(e, err),
        }
    }
}

#[inline]
pub(crate) unsafe fn pfree_try(p: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: Delegates to `pg_free`.
    unsafe {
        crate::f1::common::pg_free(p);
    }
    SiftStatus::Ok
}

mod hooks;
pub use hooks::*;
pub(crate) use pg_ext_rs::{
    r3_c_filter_inline_text_pg_try, r3_c_filter_run_window_try, r3_c_load_memory_pg_try,
    r3_c_load_stored_pg_try, r3_c_unit_group_pg_try,
};
pub(crate) use pg_ext_vet::{r3_c_filter_tids_pg_try, r3_c_vet_pg_try};
