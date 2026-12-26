//! C-ABI structs, constants, and `SIFT_HOST_TRY` PostgreSQL hook declarations
//! For (`reader*`, `src_*`, `store_ops*`, `store_prune`, `widescan`).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftArrImg, SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::{SiftColDictC, SiftColValueC};
use crate::f1::core::SiftCZoneC;
use crate::f1::core::ctest::{SiftCTestC, SiftColPredC};
use crate::f1::core::misc_state::SiftKeyRangeC;
use crate::f1::core::src_zone::{SiftColPruneC, SiftSrcPruneC, SiftSrcZoneTestsC};
use crate::f1::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::f1::pagg::types::SiftCHistDimC;

pub use crate::f1::consts::SIFT_COL_IDXPAD;
pub use crate::f1::consts::SIFT_SRC_PAD;
pub const SIFT_NIMG_TEXT_MAX: usize = 147_458;
pub const SIFT_COL_W128_TEXT: usize = 48;
pub const SIFT_SRC_DICT_ENTRY: usize = 255;
pub use crate::f1::consts::SIFT_SRC_MAX_MEAS;
pub use crate::f1::consts::SIFT_SRC_MAX_RDIMS;
pub const SIFT_SRC_MAX_BOUNDS: usize = 12;
pub const SIFT_SRC_MAX_SETS: usize = 4;
pub use crate::f1::consts::SIFT_PAGG_CAL;
pub use crate::f1::consts::SIFT_SRC_CAL;
pub use crate::f1::consts::SIFT_SRCZONE_MAX;
pub const SIFT_CRUN_HEAD_MAX: usize = 32;
pub use crate::f1::consts::SIFT_COLSRC_MAX_LEAVES;

pub const SIFT_VEC_PAD: usize = 64;
pub const SIFT_VEC_ALIGN: usize = 64;
pub use crate::f1::consts::SIFT_AGG_MAX_COLS;
pub const SIFT_AGG_MAX_MASKS: usize = 16;
pub use crate::f1::consts::SIFT_AGG_SCORE_ATTNO;
pub const SIFT_AGG_JLEAF_VATT: c_int = 16384;
pub use crate::f1::consts::SIFT_F1_MAX_ELEM_COLS;
pub const SIFT_F1_MAX_ELEM_ARRAYS: usize = 4;
pub const SIFT_F1_MAX_TYPE_TESTS: usize = 8;
pub const SIFT_STAR_MAX_DIMS: usize = 16;
pub const SIFT_STAR_MAX_KEYS: usize = 8;
pub const SSP_RANGE_LIST: c_int = 3;

pub use crate::abi::consts::SCV_CODE;
pub use crate::abi::consts::SCV_I32;
pub use crate::abi::consts::SCV_I64;
pub use crate::f1::consts::SCV_F64;

pub use crate::f1::consts::SCL_SCALAR;
pub const SCL_ARRAY: c_int = 1;
pub const SCL_OBJECT: c_int = 2;

pub use crate::f1::consts::SIFT_COLL_CODE;
pub use crate::f1::consts::SIFT_COLL_F64;
pub use crate::f1::consts::SIFT_COLL_I32;
pub use crate::f1::consts::SIFT_COLL_I64;

pub use sift_abi::col::SIFT_COLOP_EQ;
pub use sift_abi::col::SIFT_COLOP_GE;
pub use sift_abi::col::SIFT_COLOP_GT;
pub use sift_abi::col::SIFT_COLOP_IN;
pub use sift_abi::col::SIFT_COLOP_ISNULL;
pub use sift_abi::col::SIFT_COLOP_LE;
pub use sift_abi::col::SIFT_COLOP_LT;
pub use sift_abi::col::SIFT_COLOP_NE;
pub use sift_abi::col::SIFT_COLOP_NOTIN;
pub use sift_abi::col::SIFT_COLOP_NOTNULL;
pub use sift_abi::col::SIFT_COLOP_SHAPE;

pub use crate::sys::root::col::abi::SIFT_COLW_NONE;
pub const SIFT_COLW_ALL: c_int = 1;
pub use crate::sys::root::col::abi::SIFT_COLW_NONNULL;
pub const SIFT_COLW_NONNULL_NONAN: c_int = 3;
pub const SIFT_COLW_NAN: c_int = 4;
pub const SIFT_COLW_PRED: c_int = 5;
pub use crate::sys::root::col::abi::SIFT_COLW_SHAPE;

pub const SIFT_COLW_IN: c_int = 6;
pub const SIFT_COLW_NOTIN: c_int = 7;
pub const SIFT_COLW_ISNULL: c_int = 8;
pub const SIFT_COLW_NOTNULL: c_int = 9;
pub const SIFT_COLW_SHAPE_FIRST: c_int = 16;

pub const SIFT_COL_ROUND_DOWN: c_int = 1;
pub const SIFT_COL_ROUND_UP: c_int = 2;

pub const SIFT_SRC_JT_NONE: u32 = 0x20;
pub const SIFT_SRC_JT_ALL: u32 = 0x7F;
pub use crate::f1::consts::SSN_ISNULL;

pub use crate::f1::consts::SIFT_COLO_NOACL;
pub use crate::f1::consts::SIFT_COLO_POINT_ROWS;
pub use crate::f1::consts::SIFT_COLO_POINTS;

pub const SIFT_CAGG_LOOSE: u32 = 4;
pub const SIFT_COLZ_NAN: u16 = 2;
pub const SIFT_COLZ_CONST: u16 = 4;
pub const SIFT_COLZ_OVERFLOW: u16 = 8;
pub const SIFT_COLZ_INLINE: u16 = 16;

pub use sift_abi::agg::SVEC_BOOL;
pub use sift_abi::agg::SVEC_DATUM;
pub use sift_abi::agg::SVEC_F64;
pub use sift_abi::agg::SVEC_I32;
pub use sift_abi::agg::SVEC_I64;
pub use sift_abi::agg::SVEC_NUM64;
pub use sift_abi::agg::SVEC_STRVIEW;

pub use sift_abi::agg::SAGG_C_BOOL;
pub use sift_abi::agg::SAGG_C_DATUM;
pub use sift_abi::agg::SAGG_C_F64;
pub use sift_abi::agg::SAGG_C_I32;
pub use sift_abi::agg::SAGG_C_I64;
pub use sift_abi::agg::SAGG_C_TEXT;

pub const SAGG_JX_VALUE: c_int = 1;
pub const SAGG_JX_RAISES: c_int = 2;
pub const SAGG_JX_INEXACT: c_int = 3;

pub const SIFT_ARR_END: c_int = 0;
pub const SIFT_ARR_NULL: c_int = 1;
pub const SIFT_ARR_TEXT: u32 = 1;
pub const SIFT_ELEM_KIND_VALUE: i64 = 1;

pub const SIFT_F1_JSON_VALUE: u8 = 1;
pub const SIFT_F1_JSON_TYPE: u8 = 2;
pub const SIFT_F1_JSON_PRESENT: u8 = 3;
pub const SIFT_F1_JSON_HELD: u8 = 4;
pub const SIFT_F1_JSON_NUM_MATCH: u8 = 5;

pub const SIFT_FORMAT_MAJOR: c_int = 1;
pub const COL_STRAT_JSONB_EXISTS: u16 = 30;
pub const COL_STRAT_JSONB_TYPE: u16 = 32;
pub const BT_EQUAL_STRATEGY: u16 = 3;
pub const SK_ISNULL: c_int = 0x0001;
pub const SK_SEARCHARRAY: c_int = 0x0020;

// Standard PostgreSQL OIDs
pub use crate::f1::consts::CASHOID;

pub const RELKIND_RELATION: c_char = b'r' as c_char;
pub const RELKIND_MATVIEW: c_char = b'm' as c_char;
pub const TYPTYPE_ENUM: c_char = b'e' as c_char;

#[inline]
pub const fn col_nwords(n: usize) -> usize {
    n.div_ceil(512) * 8
}

#[inline]
pub const fn col_ovf_bit(i: c_int) -> u32 {
    if i >= 31 {
        1u32 << 31
    } else {
        1u32 << (i as u32)
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcWideC {
    pub cxt: *mut HostMemCtx,
    pub n: u32,
    pub cap: u32,
    pub codes: *mut u32,
    pub isnull: *mut u8,
    pub has_null: bool,
    pub nd: u32,
    pub dcap: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub blen: usize,
    pub bcap: usize,
    pub nslot: u32,
    pub slot: *mut u32,
    pub key: *mut u64,
    pub txt: *mut c_char,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColSelC {
    pub n: u32,
    pub nwords: u32,
    pub count: u32,
    pub bits: *mut u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcSelC {
    pub keep: *const c_void,
    pub compact: bool,
    pub sel: SiftColSelC,
    pub nrow: u32,
    pub units_skipped: i64,
    pub mcxt: *mut HostMemCtx,
    pub idx: *mut u32,
    pub idxcap: u32,
    pub heapoid: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColVecC {
    pub store: c_int,
    pub n: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub codes: *const u32,
    pub dict: *const SiftColDictC,
    pub voff: *const u64,
    pub vbytes: *const c_char,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub offsets: *const u32,
    pub nrows: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColUnitC {
    pub src: *mut c_void,
    pub sb: u32,
    pub nrows: u32,
    pub in_wbuf: bool,
    pub nsu: u32,
    pub except: c_int,
    pub priv_ptr: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColLaneInfoC {
    pub n: u32,
    pub nulls: bool,
    pub ovf: bool,
    pub dict: SiftColDictC,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColZoneC {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nvals: u32,
    pub nnull: u32,
    pub nosum: bool,
    pub has_nan: bool,
    pub is_const: bool,
    pub has_ovf: bool,
    pub inline_vals: bool,
    pub pad_45: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcDictC {
    pub id: *const c_void,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub order: Option<unsafe extern "C" fn(octx: *const c_void, rows: u64) -> *const u32>,
    pub octx: *const c_void,
    pub get: Option<
        unsafe extern "C" fn(
            gctx: *const c_void,
            code: u32,
            len: *mut u32,
            buf: *mut c_char,
        ) -> *const c_char,
    >,
    pub full: Option<unsafe extern "C" fn(gctx: *const c_void, self_ptr: *mut SiftSrcDictC)>,
    pub gctx: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcVecC {
    pub data: *const c_void,
    pub isnull: *const u8,
    pub dict: *const SiftSrcDictC,
    pub n: i64,
    pub ovf: *const u64,
    pub eoff: *const u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcBufC {
    pub data: *mut c_void,
    pub isnull: *mut u8,
    pub ovf: *mut u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcLeafBufC {
    pub cap: usize,
    pub data: *mut c_void,
    pub isnull: *mut u8,
    pub ovf: *mut u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcUnitC {
    pub sb: u32,
    pub nrow: c_int,
    pub nsu: u32,
    pub priv_ptr: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcZoneC {
    pub min: i64,
    pub max: i64,
    pub nvals: u32,
    pub nnull: u32,
    pub inexact: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcUnitAggC {
    pub nvals: i64,
    pub nnull: i64,
    pub has_minmax: bool,
    pub min: i64,
    pub max: i64,
    pub min_f: f64,
    pub max_f: f64,
    pub has_sums: bool,
    pub sum: [u64; 2],
    pub sumsq: [u64; 2],
    pub sum_f: f64,
    pub has_nan: bool,
    pub overflow: bool,
    pub is_const: bool,
    pub loose: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcPresenceC {
    pub wbase: i64,
    pub nwords: u64,
    pub words: *const u8,
    pub nkeys: u32,
    pub keys: *const i64,
}

impl Default for SiftSrcPresenceC {
    fn default() -> Self {
        Self {
            wbase: 0,
            nwords: 0,
            words: core::ptr::null(),
            nkeys: 0,
            keys: core::ptr::null(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcHistC {
    pub ngroups: u32,
    pub has_null: bool,
    pub key: *const i64,
    pub dict: *const SiftSrcDictC,
    pub count: *const u32,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub nn: [*const u32; SIFT_SRC_MAX_MEAS],
    pub sum: [*const [u64; 2]; SIFT_SRC_MAX_MEAS],
    pub sumf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub min: [*const i64; SIFT_SRC_MAX_MEAS],
    pub max: [*const i64; SIFT_SRC_MAX_MEAS],
    pub grain: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcRollupC {
    pub ntuples: u32,
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS],
    pub key: [*const i64; SIFT_SRC_MAX_RDIMS],
    pub isnull: [*const u8; SIFT_SRC_MAX_RDIMS],
    pub dict: [*const SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    pub count: *const u32,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub nn: [*const u32; SIFT_SRC_MAX_MEAS],
    pub sum: [*const [u64; 2]; SIFT_SRC_MAX_MEAS],
    pub sumf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub min: [*const i64; SIFT_SRC_MAX_MEAS],
    pub max: [*const i64; SIFT_SRC_MAX_MEAS],
    pub minf: [*const f64; SIFT_SRC_MAX_MEAS],
    pub maxf: [*const f64; SIFT_SRC_MAX_MEAS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcRollupNeedMeasC {
    pub leaf: c_int,
    pub sums: bool,
    pub minmax: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcRollupNeedC {
    pub all: bool,
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS + SIFT_SRC_MAX_MEAS],
    pub nmeas: c_int,
    pub meas: [SiftSrcRollupNeedMeasC; SIFT_SRC_MAX_MEAS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHeadEntC {
    pub key: i64,
    pub addr: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCRunC {
    pub raw: [u8; 20],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColWTestC {
    pub verdict: c_int,
    pub pred: SiftColPredC,
    pub nan_passes: bool,
    pub shape_tail: [u8; 15],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1IdxC {
    pub cs: *mut c_void,
    pub unit: SiftColUnitC,
    pub lay: *mut SiftSrcLayoutC,
    pub cxt: *mut HostMemCtx,
    pub dict: *mut SiftSrcDictC,
    pub hcx: *mut HostMemCtx,
    pub hdict: SiftSrcDictC,
    pub rdict: [SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    pub buf: *mut SiftSrcLeafBufC,
    pub raw: *mut bool,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub snapshot: *mut c_void,
    pub sel: SiftSrcSelC,
    pub zones: SiftSrcZoneTestsC,
    pub elems: *const SiftColPruneC,
    pub zbuf: *mut SiftColPruneC,
    pub nzbuf: c_int,
    pub wide: *mut SiftSrcWideC,
    pub wgen: *mut u64,
    pub ugen: u64,
    pub wseq: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggGranCountsC {
    pub read: u64,
    pub pruned_zone: u64,
    pub pruned_skip: u64,
    pub pruned_search: u64,
    pub bridge_rows: u64,
    pub rows: u64,
    pub vetted: u64,
    pub log_vetted: u64,
    pub reread: u64,
    pub point_rows: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColCountersC {
    pub raw_0: [u64; 2],
    pub dirty_rows: i64,
    pub raw_24: u64,
    pub units_pruned: u64,
    pub units_set: u64,
    pub raw_48: [u64; 2],
    pub point_rows: u64,
    pub raw_72: u64,
    pub rows_vetted: u64,
    pub rows_log: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColLeafMemoC {
    pub leaves: *const c_void,
    pub scope_leaves: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1RangeC {
    pub view: *const c_void,
    pub sb_lo: u32,
    pub sb_hi: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1TypeTestC {
    pub leaf: c_int,
    pub types: u32,
    pub key: bool,
    pub rootless: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ElemSpecC {
    pub objects: bool,
    pub image: u32,
    pub null_arrays: bool,
    pub none_is_null: bool,
    pub group_leaf: c_int,
    pub nchild: c_int,
    pub child_leaf: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub child_type: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub child_kind: [bool; SIFT_F1_MAX_ELEM_COLS],
    pub child_null_raises: [bool; SIFT_F1_MAX_ELEM_COLS],
    pub child_int_bits: [u8; SIFT_F1_MAX_ELEM_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftArrayLayoutC {
    pub n_parents: c_int,
    pub n_elems: u32,
    pub block_elem_off: *const u32,
    pub lengths: *const u32,
    pub offsets: *const u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ElemBatchC {
    pub layout: SiftArrayLayoutC,
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub child_data: [*const c_void; SIFT_F1_MAX_ELEM_COLS],
    pub child_valid: [*const u64; SIFT_F1_MAX_ELEM_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1ScanC {
    pub range: *const SiftF1RangeC,
    pub keep: *const c_void,
    pub elem: *const SiftF1ElemSpecC,
    pub nelem: c_int,
    pub bridge: *const c_void,
    pub ntypes: c_int,
    pub types: [SiftF1TypeTestC; SIFT_F1_MAX_TYPE_TESTS],
    pub nprunes: c_int,
    pub prunes: *mut SiftSrcPruneC,
    pub cube: *const c_void,
    pub texts: *const c_void,
    pub tid_range: bool,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub bound: *const c_void,
    pub bound_att: c_int,
    pub elems: *const SiftColPruneC,
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct SiftStrViewC {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: [u8; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1RelC {
    pub rel: *mut c_void,
    pub heap: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStoreAttC {
    pub attno: i16,
    pub typid: u32,
    pub typmod: i32,
    pub vec_type: c_int,
    pub scale: i16,
    pub prec: u8,
    pub is_jsonb: bool,
    pub is_wide: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStoreSchemaC {
    pub natts: c_int,
    pub is_table: bool,
    pub has_jsonb: bool,
    pub atts: *mut SiftStoreAttC,
    pub leaves: *mut SiftColSchema,
    pub att_first: *mut c_int,
    pub att_nleaves: *mut c_int,
    pub att_opfamily: *mut u32,
    pub leaf_kinds: *mut c_int,
    pub leaf_hints: *mut u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStoreStatsC {
    pub live_rows: f64,
    pub stored_bytes: u64,
    pub allvis_frac: f64,
    pub row_frac: f64,
    pub pad_32: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcBoundC {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub nvals: c_int,
    pub vals: *const i64,
    pub isnull: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftParPartHdrC {
    pub ngranules: u32,
    pub pad: [u32; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftParPlanC {
    pub refs: *mut c_void,
    pub ref_bytes: usize,
    pub nrefs: c_int,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub pad_36: [u8; 20],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftUnitZoneC {
    pub min: i64,
    pub max: i64,
    pub rows: u32,
    pub nnull: u32,
    pub pad_24: [u8; 24],
    pub exact: bool,
    pub vals: bool,
    pub pad_50: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggJsonValueC {
    pub text: *const c_char,
    pub tlen: u32,
    pub value: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStarRangeC {
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStarPushC {
    pub kind: c_int,
    pub pad_4: [u8; 44],
    pub nranges: c_int,
    pub ranges: *const SiftStarRangeC,
    pub pad_64: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVexprMaskInC {
    pub bits: *const u64,
    pub valid: *const u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggBatchC {
    pub n: u16,
    pub col: *const c_void,
    pub masks: *const SiftVexprMaskInC,
    pub mask: *const u64,
    pub tag: *const u64,
    pub pad_40: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1SrcElemsC {
    pub elems: *mut c_void,
    pub group: c_int,
    pub nchild: c_int,
    pub child: [c_int; SIFT_F1_MAX_ELEM_COLS],
}

mod hooks_a;
mod hooks_a_direct;
mod hooks_b;
pub use hooks_a::*;
pub use hooks_b::*;
