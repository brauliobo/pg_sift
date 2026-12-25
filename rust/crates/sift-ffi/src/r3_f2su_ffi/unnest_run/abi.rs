//! Verified C-ABI mirrors and leaf PG FFI imports for `unnest/*` (`UnRun`, `UnCol`, `UnStream`, etc.).

use core::ffi::{c_char, c_int, c_void};
use core::fmt;
use core::mem::{offset_of, size_of};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{
    CSiftBatchSel, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::flip5_agg_exec::filter_eval::CSiftClause;
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggExt, CSiftAggPipe, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem,
};
use crate::r3_aex_ffi::c_bridges::CSiftTwoGranCov;
use crate::r3_aex_ffi::unnest_plan_ffi::CSiftUnEmit;
use crate::r3_f2as_ffi::sink_ext_slice::CSiftF2PullSpec;

pub use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive};
pub(crate) use crate::f2e_f2agg_ffi::map_kmap_ffi::CSiftAggPgItem;
pub use crate::f2e_f2agg_ffi::scan_zones::CSiftColPrune;
pub use crate::r3_f2su_ffi::unnest_run::host::*;
pub use sift_abi::agg::SVEC_DATUM;

pub const UN_XELEM_COLS: usize = 16;

#[inline]
pub fn status_from_err(err: *const SiftErrBuf) -> SiftStatus {
    if !err.is_null() {
        // SAFETY: caller passes a valid `SiftErrBuf`.
        let st = unsafe { (*err).status };
        if st != 0 {
            return SiftStatus::from_u32(st);
        }
    }
    SiftStatus::ErrOom
}

/// C-ABI mirror of `SiftF2PullStats` (`src/col/f2/pull.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnPullStats {
    pub partitions_skipped: i64,
    pub parts_skipped: i64,
    pub granules_key_skipped: i64,
    pub granules_router_skipped: i64,
    pub cache: [u64; 8],
    pub granules_zone_skipped: i64,
    pub granules_dict_skipped: i64,
    pub granules_bloom_skipped: i64,
    pub granules_skip_skipped: i64,
    pub granules_elem_skipped: i64,
    pub granules_elem_dict_skipped: i64,
    pub granules_elem_elided: i64,
    pub granules_read: i64,
    pub child_chunks: i64,
    pub child_streams_skipped: i64,
    pub child_dict_granules: i64,
    pub child_dict_sparse: i64,
    pub child_str_granules: i64,
    pub dirty_rows: i64,
    pub aio_batches: i64,
    pub aio_blocks: i64,
}
pub const UN_XSTREAMS: usize = 4;
pub const UN_XTESTS: usize = 16;
pub const UN_XCMPS: usize = 4;
pub const UN_MAX_COLS: usize = 256;
pub const UN_CLAUSE_MAX_PREDS: usize = 16;
pub const UN_STAR_MAX_DIMS: usize = 16;
pub const UN_STAR_MAX_KEYS: usize = 8;
pub const UN_GATHER_NONE: u32 = u32::MAX;
pub const UN_BATCH_LIMIT: u32 = 1024;
pub const UN_ORD_LEAF: c_int = -2;
pub const UN_VEC_ALIGN: usize = 64;
pub const UN_VEC_PAD: usize = 64;

pub const UN_OID_BOOL: u32 = 16;
pub const UN_OID_INT8: u32 = 20;
pub const UN_OID_INT2: u32 = 21;
pub const UN_OID_INT4: u32 = 23;
pub const UN_OID_TEXT: u32 = 25;
pub const UN_OID_FLOAT8: u32 = 701;
pub const UN_OID_BPCHAR: u32 = 1042;
pub const UN_OID_VARCHAR: u32 = 1043;
pub const UN_OID_DATE: u32 = 1082;
pub const UN_OID_TIMESTAMP: u32 = 1114;
pub const UN_OID_TIMESTAMPTZ: u32 = 1184;
pub const UN_OID_INTERVAL: u32 = 1186;
pub const UN_OID_NUMERIC: u32 = 1700;
pub const UN_OID_JSONB: u32 = 3802;

pub const UN_CLS_I32: u32 = 1;
pub const UN_CLS_I64: u32 = 2;
pub const UN_CLS_F64: u32 = 3;
pub const UN_CLS_BOOL: u32 = 4;
pub const UN_CLS_TEXT: u32 = 5;

pub const UN_SRC_ATTR: u32 = 0;
pub const UN_SRC_DIM: u32 = 1;
pub const UN_SRC_ELEM: u32 = 2;
pub const UN_JOINED_DIM: c_int = 16;

pub const UN_E_UNNEST: u32 = 0;
pub const UN_E_RECORDSET: u32 = 1;
pub const UN_E_PATH: u32 = 2;
pub const UN_E_OBJECT_KEYS: u32 = 4;
pub const UN_E_MEMBERS: u32 = 6;
pub const UN_E_EACH: u32 = 7;
pub const UN_E_EACH_TEXT: u32 = 8;

pub const UN_SVD_PG_EXPR: u32 = 7;
pub const UN_J_INNER_EQUI: u32 = 1;
pub const UN_J_LEFT_EQUI: u32 = 2;
pub const UN_J_SEMI_EQUI: u32 = 3;
pub const UN_J_RANGE_SMALL: u32 = 5;

pub const UN_COLK_SCALAR: u8 = 1;
pub const UN_COLK_GROUP: u8 = 2;
pub const UN_COLS_INT: u8 = 1;
pub const UN_COLS_F4: u8 = 2;
pub const UN_COLS_F8: u8 = 3;
pub const UN_COLS_STR: u8 = 4;
pub const UN_COLT_BOOL: u8 = 1;
pub const UN_COLT_INT2: u8 = 2;
pub const UN_COLT_INT4: u8 = 3;
pub const UN_COLT_INT8: u8 = 4;
pub const UN_COLT_FLOAT4: u8 = 5;
pub const UN_COLT_FLOAT8: u8 = 6;
pub const UN_COLT_NUMERIC: u8 = 7;
pub const UN_COLT_TEXT: u8 = 8;
pub const UN_COLT_BYTEA: u8 = 9;

pub const UN_COLTAG_STRING: u8 = 1;
pub const UN_COLTAG_NUMBER: u8 = 2;
pub const UN_COLTAG_BOOLEAN: u8 = 3;

pub const UN_AMEM_DECODE: c_int = 3;
pub const UN_AMEM_EXPR: c_int = 4;

pub const UN_JX_NULL: c_int = 0;
pub const UN_JX_VALUE: c_int = 1;
pub const UN_JX_RAISES: c_int = 2;
pub const UN_JX_INEXACT: c_int = 3;

pub const UN_QUALS_PARTIAL: u32 = 0;
pub const UN_QUALS_EXACT: u32 = 1;
pub const UN_QUALS_EMPTY: u32 = 2;

pub const UN_FN_JOIN: c_int = 0;
pub const UN_FN_EXISTS: c_int = 1;
pub const UN_FN_GROUPS: c_int = 2;

pub const UN_SK_ISNULL: c_int = 0x0001;
pub const UN_SK_SEARCHARRAY: c_int = 0x0020;
pub const UN_SK_SEARCHNULL: c_int = 0x0040;
pub const UN_SK_SEARCHNOTNULL: c_int = 0x0080;
pub const UN_BT_EQUAL_STRAT: i16 = 3;

pub const UN_VATT_ELEM: c_int = 8192;
pub const UN_VATT_XFLAG: c_int = 12288;
pub const UN_VATT_JVIRT: c_int = 24576;
pub const UN_VATT_JSPAN: c_int = 1024;
pub const UN_VATT_JTYPE: c_int = 24576;
pub const UN_VATT_JTEXT: c_int = 25600;
pub const UN_VATT_JPRES: c_int = 28672;
pub const UN_VATT_JHELD: c_int = 29696;
pub const UN_VATT_JINT: c_int = 30720;
pub const UN_VATT_JMEMB: c_int = 31744;
pub const UN_INDEX_VAR: c_int = -3;
pub const UN_BQ_RELID: c_int = 1;

pub const UN_NODE_VAR: c_int = 1;
pub const UN_NODE_CONST: c_int = 2;
pub const UN_NODE_OPEXPR: c_int = 3;
pub const UN_NODE_FUNCEXPR: c_int = 4;
pub const UN_NODE_NULLTEST: c_int = 5;
pub const UN_NODE_BOOLEXPR: c_int = 6;
pub const UN_NODE_SAOP: c_int = 7;
pub const UN_NODE_PARAM: c_int = 9;

pub const UN_BOOL_AND: c_int = 0;
pub const UN_BOOL_OR: c_int = 1;
pub const UN_NT_IS_NULL: c_int = 0;
pub const UN_NT_IS_NOT_NULL: c_int = 1;

/// C-ABI mirror of `UnCol` (`src/col/f2/agg/unnest/int.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUnCol {
    pub leaf: c_int,
    pub cls: u32,
    pub month: bool,
    pub json: bool,
    pub jtype: bool,
    pub jbase: u8,
    pub typid: u32,
    pub jint: bool,
    pub read: bool,
    pub jsonb_cast: bool,
    pub _pad0: u8,
    pub heap_att: i16,
    pub _pad1: [u8; 2],
    pub key: *const c_char,
    pub keylen: c_int,
    pub member: bool,
    pub _pad2: [u8; 3],
    pub map: c_int,
    pub _pad3: [u8; 4],
    pub path: *mut c_void,
    pub length: bool,
    pub ileaf: bool,
    pub _pad4: [u8; 6],
    pub numeric_match: *const c_void,
    pub mask: c_int,
    pub nan_refused: bool,
    pub _pad5: [u8; 3],
    pub key_dict_gen: u64,
    pub key_dict: *const CSiftGranuleDict,
    pub key_code: u32,
    pub _pad6: [u8; 4],
}

/// C-ABI mirror of `UnMap` (`src/col/f2/agg/unnest/int.h`, 12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnMap {
    pub group: c_int,
    pub key: c_int,
    pub value: c_int,
}

/// C-ABI mirror of `UnStream` (`src/col/f2/agg/unnest/int.h`, 232 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUnStream {
    pub el: *const CSiftAggXElem,
    pub nchild: c_int,
    pub child_slot: [c_int; UN_XELEM_COLS],
    pub ctype: [u32; UN_XELEM_COLS],
    pub etype: [u32; UN_XELEM_COLS],
    pub heap_att: i16,
    pub _pad0: [u8; 2],
    pub arr: *mut c_void,
    pub typlen: i16,
    pub typbyval: bool,
    pub typalign: c_char,
    pub _pad1: [u8; 4],
    pub rec: *mut c_void,
}

/// C-ABI mirror of `UnLeaves` (`src/col/f2/agg/unnest/int.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUnLeaves {
    pub schema: *const CSiftColSchema,
    pub first: *const c_int,
    pub key_leaf: *const bool,
}

/// C-ABI mirror of `UnElemMat` (`src/col/f2/agg/unnest/int.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUnElemMat {
    pub dict_sv: *mut CSiftStrView,
    pub out: *mut CSiftStrView,
    pub lo: u32,
    pub hi: u32,
    pub has_range: bool,
    pub _pad: [u8; 7],
}

/// Exact verified C-ABI mirror of `UnRun` (`src/col/f2/agg/unnest/int.h`, 49280 bytes, align 64).
#[repr(C, align(64))]
pub struct CUnRun {
    pub path_bounds: *mut c_void,
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub host: *mut c_void,
    pub table: bool,
    pub _pad0: [u8; 7],
    pub stats: *mut CSiftAggScanStats,
    pub vet: [u8; 80],
    pub vis: [u8; 152],
    pub vis_part_gen: u64,
    pub vis_part_set: bool,
    pub vis_part_ok: bool,
    pub _pad1: [u8; 6],
    pub star: *mut c_void,
    pub stream_rejected: *mut bool,
    pub rows: *mut c_void,
    pub tidv: CSiftVec,
    pub pipe: *mut CSiftAggPipe,
    pub _pad_bs: [u8; 56],
    pub bs: CSiftBatchSel,
    pub obs: CSiftBatchSel,
    pub ncols: c_int,
    pub cols_cap: c_int,
    pub cols: *mut CUnCol,
    pub nmasks: c_int,
    pub nel: c_int,
    pub row_slot: c_int,
    pub eused: [bool; UN_XELEM_COLS],
    pub nst: c_int,
    pub st: [CUnStream; UN_XSTREAMS],
    pub nmaps: c_int,
    pub maps_cap: c_int,
    pub map: *mut CUnMap,
    pub estate: *mut c_void,
    pub econtext: *mut c_void,
    pub hrow: *mut c_void,
    pub hqual: *mut c_void,
    pub probe: *mut c_void,
    pub r#where: CSiftClause,
    pub has_where: bool,
    pub where_flags: bool,
    pub where_preds: bool,
    pub where_empty: bool,
    pub _pad2: [u8; 4],
    pub vqual_exact: *mut c_void,
    pub pre_vet: CSiftClause,
    pub pv_col: [c_int; UN_CLAUSE_MAX_PREDS],
    pub npv_cols: c_int,
    pub _pad3: [u8; 4],
    pub wvecs: *mut *mut CSiftVec,
    pub wcol: *mut c_int,
    pub eev: *mut c_void,
    pub bq: *mut c_void,
    pub nbq: c_int,
    pub bqcol: [c_int; UN_MAX_COLS],
    pub _pad4: [u8; 4],
    pub bqv: [CSiftVec; UN_MAX_COLS],
    pub tests: *mut c_void,
    pub ntests: c_int,
    pub outer_slot: [c_int; UN_XTESTS * UN_XCMPS],
    pub outer_att: [i16; UN_XTESTS * UN_XCMPS],
    pub doc_slot: [c_int; UN_XTESTS],
    pub _pad5: [u8; 4],
    pub heap_test: [*mut c_void; UN_XTESTS],
    pub flag_used: [bool; UN_XTESTS],
    pub flag_valid: [*mut u64; UN_XTESTS],
    pub flag_data: [*mut i64; UN_XTESTS],
    pub flagv: [CSiftVec; UN_XTESTS],
    pub held: [u64; VEC_WORDS],
    pub failed: [u64; VEC_WORDS],
    pub raised: [u64; VEC_WORDS],
    pub heap: [u64; VEC_WORDS],
    pub yes: [[u64; VEC_WORDS]; UN_XTESTS],
    pub known: [[u64; VEC_WORDS]; UN_XTESTS],
    pub em: CSiftUnEmit,
    pub fv: *mut CSiftVec,
    pub jdata: *mut *mut c_void,
    pub jvalid: *mut *mut u64,
    pub pull: *mut c_void,
    pub reread_gran: i64,
    pub ps: CSiftF2PullSpec,
    pub pcol: *mut c_int,
    pub snap: *mut c_void,
    pub pairs: *mut c_void,
    pub pulled: u32,
    pub seen: u32,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub bcx: *mut c_void,
    pub rmt: [u8; 112],
    pub ccx: *mut c_void,
    pub hb: [u8; 56],
    pub elem_kdict: [[CSiftKeyDict; UN_XELEM_COLS]; UN_XSTREAMS],
    pub mat_cx: *mut c_void,
    pub mat_gen: u64,
    pub mat_reserved: u64,
    pub budget: *mut c_void,
    pub mat: [[CUnElemMat; UN_XELEM_COLS]; UN_XSTREAMS],
    pub dict_map: *mut c_void,
    pub parent_match_mask: u32,
    pub _pad6: [u8; 4],
    pub parent_match: [*mut u32; UN_STAR_MAX_DIMS],
    pub parent_match_out: [*mut u32; UN_STAR_MAX_DIMS],
    pub scope_col: c_int,
    pub _pad7: [u8; 4],
    pub xtest: *mut c_void,
    pub doc_cache: *mut c_void,
    pub doc_cache_n: c_int,
    pub doc_cache_cap: c_int,
    pub doc_cache_last_tid: u64,
    pub doc_cache_has_tid: bool,
    pub _pad8: [u8; 7],
    pub two_cov: *const CSiftTwoCoverage,
    pub cov_date_col: c_int,
    pub _pad9: [u8; 4],
    pub cov_cache_gen: u64,
    pub cov_cache_g: u32,
    pub cov_cache_valid: bool,
    pub _pad10: [u8; 3],
    pub cov_cache_entry: *const CSiftTwoGranCov,
    pub _pad_tail: [u8; 48],
}

const _: () = {
    assert!(size_of::<CUnCol>() == 104);
    assert!(size_of::<CUnMap>() == 12);
    assert!(size_of::<CUnStream>() == 232);
    assert!(size_of::<CUnLeaves>() == 24);
    assert!(size_of::<CUnElemMat>() == 32);
    assert!(size_of::<CUnRun>() == 49280);
    assert!(offset_of!(CUnRun, spec) == 8);
    assert!(offset_of!(CUnRun, stats) == 40);
    assert!(offset_of!(CUnRun, pipe) == 384);
    assert!(offset_of!(CUnRun, bs) == 448);
    assert!(offset_of!(CUnRun, nel) == 9300);
    assert!(offset_of!(CUnRun, st) == 9328);
    assert!(offset_of!(CUnRun, r#where) == 10312);
    assert!(offset_of!(CUnRun, pre_vet) == 12384);
    assert!(offset_of!(CUnRun, bq) == 14536);
    assert!(offset_of!(CUnRun, tests) == 31960);
    assert!(offset_of!(CUnRun, em) == 43064);
    assert!(offset_of!(CUnRun, ps) == 43320);
    assert!(offset_of!(CUnRun, budget) == 46816);
    assert!(offset_of!(CUnRun, dict_map) == 48872);
    assert!(offset_of!(CUnRun, xtest) == 49152);
    assert!(offset_of!(CUnRun, two_cov) == 49192);
    assert!(offset_of!(CUnRun, cov_cache_entry) == 49224);
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUNodeInfo {
    pub kind: c_int,
    pub oid: u32,
    pub oid2: u32,
    pub i1: c_int,
    pub i2: c_int,
    pub b1: bool,
    pub val: usize,
    pub p1: *const c_void,
    pub p2: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanKeyData {
    pub sk_flags: c_int,
    pub sk_attno: i16,
    pub sk_strategy: i16,
    pub sk_subtype: u32,
    pub sk_collation: u32,
    pub sk_func: [u8; 48],
    pub sk_argument: usize,
}
const _: () = {
    assert!(size_of::<CScanKeyData>() == 72);
    assert!(offset_of!(CScanKeyData, sk_argument) == 64);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScanArm {
    pub spec: *const CSiftAggSpec,
    pub group: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub _pad: usize,
    pub star: *mut c_void,
}
const _: () = {
    assert!(size_of::<CSiftAggScanArm>() == 40);
    assert!(offset_of!(CSiftAggScanArm, star) == 32);
};

#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct CSiftAggFuseCohort {
    pub narms: c_int,
    pub _rest: [u8; 716],
}
impl fmt::Debug for CSiftAggFuseCohort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CSiftAggFuseCohort")
            .field("narms", &self.narms)
            .finish()
    }
}
const _: () = {
    assert!(size_of::<CSiftAggFuseCohort>() == 720);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoCoverage {
    pub cx: *mut c_void,
    pub date_leaf: c_int,
    pub any_covered: bool,
    pub any_uncovered: bool,
    pub _pad0: [u8; 2],
    pub all_arms_mask: u32,
    pub partial_arms: bool,
    pub _pad1: [u8; 3],
    pub entries: *const CSiftTwoGranCov,
    pub nentries: c_int,
    pub cap: c_int,
    pub ht: *const u32,
    pub hmask: u32,
    pub _pad2: [u8; 4],
}
const _: () = {
    assert!(size_of::<CSiftTwoCoverage>() == 56);
    assert!(offset_of!(CSiftTwoCoverage, entries) == 24);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPathBound {
    pub stream: c_int,
    pub slot: c_int,
    pub value: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnColumn {
    pub r#type: u32,
    pub month: bool,
    pub nan_refused: bool,
    pub _pad: [u8; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnLayout {
    pub cols: *const CSiftUnColumn,
    pub etype: *const u32,
    pub nmain: c_int,
    pub _pad: [u8; 4],
    pub fact: unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, bool) -> c_int,
    pub arg: *mut c_void,
}

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub _pad0: [u8; 2],
    pub typid: u32,
    pub _pad1: [u8; 4],
    pub scale: i16,
    pub _pad2: [u8; 26],
}
const _: () = {
    assert!(size_of::<CSiftAggInCol>() == 40);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnArith {
    pub nin: c_int,
    pub r#in: [c_int; 5],
    pub _pad: [u8; 8],
}
const _: () = {
    assert!(size_of::<CSiftUnArith>() == 32);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUHeapIter {
    pub st: *const CUnStream,
    pub it: *mut c_void,
    pub done: bool,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarPush {
    pub kind: u32,
    pub _pad0: [u8; 4],
    pub keys: *const i64,
    pub rows: *const u32,
    pub nkeys: u32,
    pub _pad1: [u8; 4],
    pub lo: i64,
    pub hi: i64,
    pub _pad2: [u8; 16],
    pub empty: bool,
    pub _pad3: [u8; 7],
}
const _: () = {
    assert!(size_of::<CSiftStarPush>() == 72);
    assert!(offset_of!(CSiftStarPush, empty) == 64);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScanSrc {
    pub spec: *const CSiftAggSpec,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub router: *const c_void,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub _pad0: [u8; 12],
    pub nrt: c_int,
    pub _pad1: [u8; 4],
    pub ops: *const c_void,
    pub _pad2: [u8; 40],
}
const _: () = {
    assert!(size_of::<CSiftAggScanSrc>() == 112);
    assert!(offset_of!(CSiftAggScanSrc, ops) == 64);
};

#[repr(C)]
pub struct CSiftAggState {
    pub _pad0: [u8; 264],
    pub spec: *const CSiftAggSpec,
    pub _pad1: [u8; 36],
    pub nsources: c_int,
    pub sources: *mut CSiftAggScanSrc,
    pub _pad2: [u8; 176],
    pub stats: CSiftAggScanStats,
    pub _pad3: [u8; 32],
    pub star: *mut c_void,
    pub _pad4: [u8; 72],
    pub ran: bool,
    pub _pad5: [u8; 7],
    pub arm: [u8; 680],
    pub _pad6: [u8; 24],
}
const _: () = {
    assert!(size_of::<CSiftAggState>() == 1952);
    assert!(offset_of!(CSiftAggState, spec) == 264);
    assert!(offset_of!(CSiftAggState, nsources) == 308);
    assert!(offset_of!(CSiftAggState, sources) == 312);
    assert!(offset_of!(CSiftAggState, stats) == 496);
    assert!(offset_of!(CSiftAggState, star) == 1160);
    assert!(offset_of!(CSiftAggState, ran) == 1240);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParPlan {
    pub refs: *mut c_void,
    pub ref_bytes: usize,
    pub _pad: [u8; 40],
}
const _: () = {
    assert!(size_of::<CSiftParPlan>() == 56);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgExprHdr {
    pub _pad0: [u8; 16],
    pub restype: u32,
    pub _pad1: [u8; 28],
    pub econtext: *mut c_void,
    pub slot: *mut c_void,
}

#[inline]
pub const fn vec_type_of_cls(cls: u32) -> u32 {
    if cls == UN_CLS_F64 {
        SVEC_F64
    } else if cls == UN_CLS_TEXT {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    }
}

#[inline]
pub fn unnest_class_of_oid(typid: u32) -> u32 {
    match typid {
        UN_OID_TEXT | UN_OID_VARCHAR | UN_OID_BPCHAR => UN_CLS_TEXT,
        UN_OID_FLOAT8 => UN_CLS_F64,
        UN_OID_BOOL => UN_CLS_BOOL,
        UN_OID_INT2 | UN_OID_INT4 | UN_OID_DATE => UN_CLS_I32,
        _ => crate::agg1_exec_ffi::agg_class_of_oid(typid),
    }
}

#[inline]
pub const fn vec_type_of_oid(typid: u32) -> u32 {
    match typid {
        UN_OID_INT2 | UN_OID_INT4 | UN_OID_DATE => SVEC_I32,
        UN_OID_BOOL => SVEC_BOOL,
        UN_OID_FLOAT8 => SVEC_F64,
        UN_OID_TEXT | UN_OID_VARCHAR | UN_OID_BPCHAR => SVEC_STRVIEW,
        UN_OID_INT8 | UN_OID_TIMESTAMP | UN_OID_TIMESTAMPTZ => SVEC_I64,
        _ => 7, // SVEC_DATUM
    }
}

#[inline]
pub fn ext_stream(x: &CSiftAggExt, s: usize) -> &CSiftAggXElem {
    if s == 0 { &x.elem } else { &x.streams[s - 1] }
}

#[inline]
pub fn elem_ord_slot(e: &CSiftAggXElem) -> c_int {
    for c in 0..(e.ncols.max(0) as usize) {
        if e.col_leaf[c] == UN_ORD_LEAF {
            return c as c_int;
        }
    }
    -1
}

#[inline]
pub fn flag_slot(u: &CUnRun, k: usize) -> usize {
    // SAFETY: `u.spec` is valid.
    let nd = unsafe { (*u.spec).nderive.max(0) as usize };
    u.ncols as usize + u.nel as usize + nd + k
}

#[inline]
pub const fn vatt_is_json(att: c_int) -> bool {
    att >= UN_VATT_JVIRT
}
#[inline]
pub const fn vatt_is_type(att: c_int) -> bool {
    (att >= UN_VATT_JTYPE && att < UN_VATT_JTEXT) || vatt_is_presence(att)
}
#[inline]
pub const fn vatt_is_presence(att: c_int) -> bool {
    att >= UN_VATT_JPRES && att < UN_VATT_JPRES + UN_VATT_JSPAN
}
#[inline]
pub const fn vatt_is_int_cast(att: c_int) -> bool {
    att >= UN_VATT_JINT && att < UN_VATT_JINT + UN_VATT_JSPAN
}
#[inline]
pub const fn vatt_is_member(att: c_int) -> bool {
    att >= UN_VATT_JMEMB
}
#[inline]
pub const fn vatt_leaf(att: c_int) -> c_int {
    (att - UN_VATT_JVIRT) % UN_VATT_JSPAN
}
#[inline]
pub const fn col_is_flag(c: &CSiftAggCol) -> bool {
    c.src == UN_SRC_ATTR
        && c.derive == 0
        && c.attno >= UN_VATT_XFLAG
        && c.attno < UN_VATT_XFLAG + UN_XTESTS as c_int
}
#[inline]
pub fn xdim_key_is_col(xd: &crate::r3_aex_ffi::agg_abi::CSiftAggXDim, k: usize) -> bool {
    xd.kx[k] == 0
}
#[inline]
pub fn xdim_key_col(xd: &crate::r3_aex_ffi::agg_abi::CSiftAggXDim, k: usize) -> CSiftAggCol {
    let mut c: CSiftAggCol = unsafe { core::mem::zeroed() };
    c.src = xd.fsrc[k];
    c.attno = xd.fatt[k];
    c.typid = xd.ftype[k];
    c.dim = xd.fdim[k];
    c.slot = xd.fslot[k];
    c
}
#[inline]
pub fn spec_nvec(s: &CSiftAggSpec) -> usize {
    let mut at = 2 * s.naggs;
    for i in 0..(s.naggs.max(0) as usize) {
        // SAFETY: `i < s.naggs`.
        at += unsafe { (*s.agg.add(i)).nxcols };
    }
    let f = if s.nfcols > 0 { s.nfcols } else { 0 };
    (at + f).max(0) as usize
}
#[inline]
pub fn spec_key_bin(
    s: &CSiftAggSpec,
    k: c_int,
) -> Option<&crate::r3_aex_ffi::agg_abi::CSiftAggBin> {
    for i in 0..(s.nbins.max(0) as usize) {
        if s.bin[i].key == k {
            return Some(&s.bin[i]);
        }
    }
    None
}
#[inline]
pub const fn star_emptied_by_dim(mode: u32) -> bool {
    matches!(mode, 1 | 3 | 5 | 8)
}
#[inline]
pub const fn star_period(mode: u32) -> bool {
    matches!(mode, 5 | 8 | 9 | 10 | 12)
}
#[inline]
pub const fn star_filters(mode: u32) -> bool {
    matches!(mode, 3 | 4 | 8 | 9)
}
#[inline]
pub const fn star_preserves_dim(mode: u32) -> bool {
    matches!(mode, 6 | 7 | 10 | 11)
}
#[inline]
pub const fn star_keeps_fact(mode: u32) -> bool {
    matches!(mode, 2 | 7 | 12)
}
#[inline]
pub fn f8_exact_int(f: f64) -> bool {
    f.is_finite() && f.abs() < 9_007_199_254_740_992.0 && f.trunc() == f
}
#[inline]
pub fn make_str_view(p: *const u8, len: u32) -> CSiftStrView {
    let mut sv = CSiftStrView::empty();
    sv.len = len;
    if len <= 12 {
        if len > 0 && !p.is_null() {
            // SAFETY: inline 12-byte buffer in `CSiftStrView`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    p,
                    core::ptr::addr_of_mut!(sv.prefix).cast::<u8>(),
                    len as usize,
                );
            }
        }
    } else {
        // SAFETY: `p` has `len > 12` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(p, core::ptr::addr_of_mut!(sv.prefix).cast::<u8>(), 4);
        }
        sv.u.ptr = p.cast();
    }
    sv
}

impl fmt::Debug for CUnRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CUnRun")
            .field("ncols", &self.ncols)
            .field("nst", &self.nst)
            .finish()
    }
}

impl fmt::Debug for CSiftAggState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CSiftAggState")
            .field("nsources", &self.nsources)
            .finish()
    }
}

/// Shared `CColKeys` builder (`col/am/preds.h`) used by both `unnest_run/rows` and `unnest_where`.
#[inline]
pub fn make_col_keys(
    sch: &CSiftColSchema,
    first: *const c_int,
    idesc: *mut c_void,
    bare_bytea: bool,
    whole_jsonb: bool,
) -> crate::r3_tbl2_ffi::col_am_preds_core::CColKeys {
    crate::r3_tbl2_ffi::col_am_preds_core::CColKeys {
        defs: sch.cols.cast(),
        ndefs: sch.ncols,
        first,
        idesc,
        bare_bytea,
        whole_jsonb,
        infix: false,
        key_leaf: None,
        key_leaf_arg: core::ptr::null(),
        recheck: false,
    }
}

/// Allocates `count` items of `T` in PG `cx` (or `CurrentMemoryContext` when null).
///
/// # Safety
/// `cx` (if non-null) and `err` must be valid.
#[inline]
pub unsafe fn pg_alloc_slice<T>(
    cx: *mut c_void,
    count: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let p = unsafe {
        u_pg_alloc(
            cx,
            core::ptr::null_mut(),
            0,
            count * size_of::<T>(),
            0,
            zero,
            err,
        )
    };
    if p.is_null() {
        return Err(status_from_err(err));
    }
    Ok(p.cast())
}

/// Fetches relation metadata (`TupleDesc`, `headerless`, `natts`) under `SIFT_HOST_TRY`.
///
/// # Safety
/// `host` and `err` must be valid.
#[inline]
pub unsafe fn pg_rel_meta_query(
    host: *mut c_void,
    mut store: *const c_void,
    open_store: bool,
    err: *mut SiftErrBuf,
) -> Result<(*const c_void, *mut c_void, bool, c_int), SiftStatus> {
    let mut td: *mut c_void = core::ptr::null_mut();
    let mut hdrless = false;
    let mut natts = 0i32;
    let st = unsafe {
        u_pg_rel_meta(
            host,
            &mut store,
            open_store,
            &mut td,
            &mut hdrless,
            &mut natts,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((store, td, hdrless, natts))
}

#[inline]
pub fn opt_ptr<T>(s: &[T]) -> *const T {
    if s.is_empty() {
        core::ptr::null()
    } else {
        s.as_ptr()
    }
}

#[inline]
pub fn opt_mut_ptr<T>(s: &mut [T]) -> *mut T {
    if s.is_empty() {
        core::ptr::null_mut()
    } else {
        s.as_mut_ptr()
    }
}

/// Reads `SiftMemTracker.root_cx` (offset 8, right after `const char *name`).
///
/// # Safety
/// `u.rmt` must have been initialized by `sift_rs_r3_mem_init`.
#[inline]
pub unsafe fn un_rmt_root_cx(u: &CUnRun) -> *mut c_void {
    unsafe { *u.rmt.as_ptr().cast::<*mut c_void>().add(1) }
}
