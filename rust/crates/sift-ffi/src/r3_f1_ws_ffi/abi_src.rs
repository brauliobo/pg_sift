//! Typed `#[repr(C)]` C-ABI mirrors for `SiftF1Src`, `SiftColSource`,
//! `SiftDirSnapshot`, `SiftColIndexStats`, `SiftAggSpec`, and `ScanKeyData`.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::ffi::CItemPointerData;

use sift_abi::HostMemCtx;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::ctest::{SiftCTestC, SiftColPredC};
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::r3_csys_ffi::vis::CSiftVis;
use crate::r3_f1_ws_ffi::abi::{
    SIFT_AGG_MAX_COLS, SIFT_AGG_MAX_MASKS, SIFT_F1_MAX_ELEM_ARRAYS, SIFT_F1_MAX_ELEM_COLS,
    SIFT_F1_MAX_TYPE_TESTS, SiftF1ElemBatchC, SiftF1RelC, SiftF1SrcElemsC, SiftF1TypeTestC,
    SiftSrcUnitC, SiftSrcVecC, SiftVexprMaskInC,
};
use crate::r3_f1_ws_ffi::scan::{
    COL_TEST_CACHE, ColCursorC, ColGOrdMemC, ColMemC, ColTestC, ColUnitC, SIFT_GORD_PIN_MAX,
    SiftColCountersFullC, SiftColVisibilityC,
};
use crate::r3_f1_ws_ffi::store_ops_member::SiftF1MemberC;
use crate::r3_f1_ws_ffi::wbuf::{SiftCWbufKeysC, SiftCWbufTokenC, SiftSegEntryC};

pub const INDEX_MAX_KEYS: usize = 32;
pub const SIFT_F1_MAX_TEXT_TESTS: usize = 8;
pub const SIFT_TOMB_MEMO: usize = 4;
pub const SIFT_F1_MAX_READ: usize =
    SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1);

/// C-ABI mirror of `SiftColIndexStats` (`src/col/api/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColIndexStatsC {
    pub nrows: u64,
    pub nsegments: u32,
    pub nwbuf: u32,
    pub wbuf_ovf: u32,
    pub wbuf_jnull: u32,
    pub wbuf_ovf_rows: u64,
    pub bytes: u64,
    pub nunits: u32,
    pub keyed_frac: f64,
    pub allvisible_frac: f64,
    pub clean_frac: f64,
    pub heap_pages: u32,
}

/// C-ABI mirror of `SiftDirSnapshot` (`src/core/f1/store/store.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirSnapshotC {
    pub meta: [u64; 88],
    pub version: u32,
    pub nsegs: c_int,
    pub partial: bool,
    pub chain: *mut u32,
    pub nchain: c_int,
}

impl SiftDirSnapshotC {
    /// Returns a pointer to the flexible array member `segs[]`.
    ///
    /// # Safety
    /// `self` must point to a valid `SiftDirSnapshot` allocation.
    #[inline]
    pub unsafe fn segs_ptr(&self) -> *const SiftSegEntryC {
        // SAFETY: `segs[]` immediately follows the 736-byte fixed header.
        unsafe { (self as *const Self).add(1).cast::<SiftSegEntryC>() }
    }
}

/// C-ABI mirror of `SiftAggSource` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggSourceC {
    pub next: *const c_void,
    pub skip: *const c_void,
    pub fetch: *const c_void,
    pub close: *const c_void,
    pub raise: *const c_void,
    pub granules: *const c_void,
}

/// C-ABI mirror of `SiftDeltaReader` (`src/core/store/delta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDeltaReaderC {
    pub snapshot: *mut c_void,
    pub source: *mut c_void,
    pub position: u32,
}

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInColC {
    pub attno: i16,
    pub typid: u32,
    pub r#type: c_int,
    pub scale: i16,
    pub prec: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
}

/// C-ABI mirror of `SiftAggInMask` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInMaskC {
    pub attno: i16,
    pub key: *mut c_char,
}

/// C-ABI mirror of `SiftAggInput` (`src/agg/batch_source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInputC {
    pub indexoid: u32,
    pub is_table: bool,
    pub nkeys: c_int,
    pub keys: [i16; INDEX_MAX_KEYS],
    pub ncols: c_int,
    pub col: [SiftAggInColC; SIFT_AGG_MAX_COLS],
    pub nmasks: c_int,
    pub mask: [SiftAggInMaskC; SIFT_AGG_MAX_MASKS],
    pub estate: *mut c_void,
    pub part_att: *const i16,
    pub sip: *const c_void,
    pub sip_slot: c_int,
    pub sip_stats: *mut c_void,
    pub par: *const c_void,
}

/// C-ABI mirror of `SiftF1TextTest` (`src/col/f1/store_src.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1TextTestC {
    pub leaf: c_int,
    pub q: *const c_void,
    pub dict: *const c_void,
    pub pass: *mut bool,
}

/// C-ABI mirror of `SiftVec` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVecC {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub r#type: c_int,
    pub scale: i16,
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}

/// C-ABI mirror of `SiftF1Src` (`src/col/f1/store_src.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1SrcC {
    pub base: SiftAggSourceC,
    pub cx: *mut HostMemCtx,
    pub unit_cx: *mut HostMemCtx,
    pub batch_cx: *mut HostMemCtx,
    pub rels: SiftF1RelC,
    pub snap: *mut c_void,
    pub delta: SiftDeltaReaderC,
    pub rd: *const c_void,
    pub src: *mut c_void,
    pub units_read: u64,
    pub units_search: u64,
    pub rows_bridge: u64,
    pub rows_read: u64,
    pub rows_reread: u64,
    pub reread: [u64; SIFT_VEC_WORDS],
    pub r#in: SiftAggInputC,
    pub lay: *const SiftSrcLayoutC,
    pub col_leaf: [*const SiftSrcLeafC; SIFT_AGG_MAX_COLS],
    pub col_read: [c_int; SIFT_AGG_MAX_COLS],
    pub col_mem: [*mut SiftF1MemberC; SIFT_AGG_MAX_COLS],
    pub mem_att: [i16; SIFT_AGG_MAX_COLS],
    pub jkind: [u8; SIFT_AGG_MAX_COLS],
    pub jleaf: [*const SiftSrcLeafC; SIFT_AGG_MAX_COLS],
    pub unheld: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_unheld: [bool; SIFT_AGG_MAX_COLS],
    pub raises: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_raises: bool,
    pub jtag: [*mut u8; SIFT_AGG_MAX_COLS],
    pub jrootless: [bool; SIFT_AGG_MAX_COLS],
    pub ndocs: c_int,
    pub doc_col: [c_int; SIFT_AGG_MAX_COLS],
    pub doc_att: [i16; SIFT_AGG_MAX_COLS],
    pub mask_leaf: [*const SiftSrcLeafC; SIFT_AGG_MAX_MASKS],
    pub mask_read: [c_int; SIFT_AGG_MAX_MASKS],
    pub nread: c_int,
    pub read_leaf: [c_int; SIFT_F1_MAX_READ],
    pub read_vec: [SiftSrcVecC; SIFT_F1_MAX_READ],
    pub nelem: c_int,
    pub elem: [SiftF1SrcElemsC; SIFT_F1_MAX_ELEM_ARRAYS],
    pub elem_batch: [*const SiftF1ElemBatchC; SIFT_F1_MAX_ELEM_ARRAYS],
    pub unit: SiftSrcUnitC,
    pub in_unit: bool,
    pub vet_unit: bool,
    pub vet_from: c_int,
    pub bits: *mut u64,
    pub pos: c_int,
    pub quals: *mut c_void,
    pub prune: *const SiftSrcPruneC,
    pub nprune: c_int,
    pub view: *const c_void,
    pub bridge: *const c_void,
    pub hot: *const c_void,
    pub cube: *const c_void,
    pub tid_range: bool,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub ntypes: c_int,
    pub types: [SiftF1TypeTestC; SIFT_F1_MAX_TYPE_TESTS],
    pub ntexts: c_int,
    pub texts: [SiftF1TextTestC; SIFT_F1_MAX_TEXT_TESTS],
    pub score_col: c_int,
    pub kept: [u64; SIFT_VEC_WORDS],
    pub score: [f32; SIFT_VEC_LEN],
    pub vctx: *mut c_void,
    pub fslot: *mut c_void,
    pub doc_estate: *mut c_void,
    pub doc_expr: *mut *mut c_void,
    pub index_fetch: *mut c_void,
    pub vec: [SiftVecC; SIFT_AGG_MAX_COLS],
    pub data: [*mut c_void; SIFT_AGG_MAX_COLS],
    pub valid: [*mut u64; SIFT_AGG_MAX_COLS],
    pub nan: [*mut u64; SIFT_AGG_MAX_COLS],
    pub has_nan: [bool; SIFT_AGG_MAX_COLS],
    pub typlen: [i16; SIFT_AGG_MAX_COLS],
    pub typbyval: [bool; SIFT_AGG_MAX_COLS],
    pub masks: [SiftVexprMaskInC; SIFT_AGG_MAX_MASKS],
    pub mbits: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub mvalid: [*mut u64; SIFT_AGG_MAX_MASKS],
    pub mask: [u64; SIFT_VEC_WORDS],
    pub tag: [u64; SIFT_VEC_LEN],
    pub ords: [u32; SIFT_VEC_LEN],
    pub tids: [CItemPointerData; SIFT_VEC_LEN],
}

/// C-ABI mirror of `SiftAggSpec` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggSpecC {
    pub _head: [u64; 861],
    pub vqual: *mut c_void,
    pub vqual_prune_n: c_int,
    pub _mid_pad: u32,
    pub _mid: [u64; 2449],
    pub tid_range: bool,
    pub _tid_pad: [u8; 7],
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub _tail: [u64; 4],
}

/// C-ABI mirror of PostgreSQL `ScanKeyData` (`access/skey.h`, 72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ScanKeyDataC {
    pub sk_flags: c_int,
    pub sk_attno: i16,
    pub sk_strategy: u16,
    pub sk_subtype: u32,
    pub sk_collation: u32,
    pub _sk_func: [u64; 6],
    pub sk_argument: usize,
}

/// C-ABI mirror of `SiftRing` (`src/core/ring.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRingC {
    pub count: u32,
}

/// C-ABI mirror of `SiftTombMemo` (`src/core/f1/tomb/tomb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTombMemoC {
    pub xid: [u32; SIFT_TOMB_MEMO],
    pub verdict: [u8; SIFT_TOMB_MEMO],
    pub ring: SiftRingC,
}

/// C-ABI mirror of `SiftColSource` (`src/col/f1/scan/int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftColSourceC {
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub mcxt: *mut HostMemCtx,
    pub arena: *mut HostMemCtx,
    pub scan: *mut HostMemCtx,
    pub snap: *mut c_void,
    pub flags: u32,
    pub schema: *const SiftColSchema,
    pub dir_checked: u32,
    pub dir_current: bool,
    pub keys: SiftKeyRangeC,
    pub dirbuf: c_int,
    pub vis: CSiftVis,
    pub visibility: SiftColVisibilityC,
    pub hflog: *mut c_void,
    pub hfmemo: SiftTombMemoC,
    pub hfgen: u64,
    pub hfblocks: *mut c_void,
    pub dvov: *mut c_void,
    pub hf: c_int,
    pub begun: bool,
    pub super_flag: bool,
    pub gxcx: *mut HostMemCtx,
    pub gcx: *mut HostMemCtx,
    pub sd_map: *mut c_void,
    pub chunk_units: *mut u32,
    pub units_loaded: u32,
    pub plan_want: *mut u8,
    pub plan_cold: bool,
    pub ahead_kept: *mut u64,
    pub nseg: c_int,
    pub seg: *mut ColCursorC,
    pub chead: *mut u64,
    pub nchead: c_int,
    pub hvalid: bool,
    pub hstale: bool,
    pub bound: *const c_void,
    pub bound_col: c_int,
    pub back: bool,
    pub mem: *mut ColMemC,
    pub nmem: c_int,
    pub memseq: u32,
    pub capmem: c_int,
    pub mem_loaded: bool,
    pub mem_partial: bool,
    pub mem_keys: SiftCWbufKeysC,
    pub gb: *mut *mut SiftColBatchC,
    pub ngb: c_int,
    pub gb_leaf: c_int,
    pub gb_gleaf: c_int,
    pub gfsrc: bool,
    pub gf_leaf: c_int,
    pub gf_gleaf: c_int,
    pub gf_n: c_int,
    pub gf_vals: [i64; SIFT_GORD_PIN_MAX],
    pub gfmem: [*mut ColGOrdMemC; SIFT_GORD_PIN_MAX],
    pub wtok: *mut SiftCWbufTokenC,
    pub nwtok: c_int,
    pub order: *mut *mut ColMemC,
    pub norder: c_int,
    pub ocur: c_int,
    pub heap_sbs: u32,
    pub cu: ColUnitC,
    pub unit_seg: *mut c_void,
    pub inl_seq: u64,
    pub sigcx: *mut HostMemCtx,
    pub sig: *mut SiftColPredC,
    pub nsig: c_int,
    pub sigsrc: *mut *const SiftColValueC,
    pub sigtest: *mut *mut SiftCTestC,
    pub sigzone: *const SiftColPruneC,
    pub sig_gen: u32,
    pub counted: u32,
    pub ntests: c_int,
    pub test_ring: SiftRingC,
    pub cnt: SiftColCountersFullC,
    pub ptid: *mut u64,
    pub ptid_unsorted: bool,
    pub nptid: u32,
    pub capptid: u32,
    pub pstream: c_int,
    pub gpin_leaf: c_int,
    pub galeaf1: c_int,
    pub gpin_n: c_int,
    pub gpin_vals: [i64; SIFT_GORD_PIN_MAX],
    pub dir: *mut SiftDirSnapshotC,
    pub gper: c_int,
    pub gmem: [*mut ColGOrdMemC; SIFT_GORD_PIN_MAX],
    pub tests: [ColTestC; COL_TEST_CACHE],
}

const _: () = {
    assert!(core::mem::size_of::<ScanKeyDataC>() == 72);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_flags) == 0);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_attno) == 4);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_strategy) == 6);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_subtype) == 8);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_collation) == 12);
    assert!(core::mem::offset_of!(ScanKeyDataC, sk_argument) == 64);
};
