pub use crate::f2::scope::unnest::run::host::*;
pub(crate) use crate::shared::CSiftAggPgItem;
pub use crate::shared::CSiftColPrune;
use crate::shared::{
    CPreaggKeyDict, CSiftAggExt, CSiftAggPipe, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem,
    CSiftBatchSel, CSiftClause, CSiftColSchema, CSiftF2PullSpec, CSiftStrView, CSiftTwoGranCov,
    CSiftUnEmit, CSiftVec,
};
pub use crate::shared::{CSiftAggCol, CSiftAggDerive};
use core::ffi::{c_char, c_int, c_void};
use core::fmt;
use core::mem::{offset_of, size_of};
pub use sift_abi::agg::SVEC_DATUM;
use sift_abi::agg::{SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_vec::VEC_WORDS;
pub const UN_XELEM_COLS: usize = 16;
#[inline]
pub fn status_from_err(err: *const SiftErrBuf) -> SiftStatus {
    if !err.is_null() {
        let st = unsafe { (*err).status };
        if st != 0 {
            return SiftStatus::from_u32(st);
        }
    }
    SiftStatus::ErrOom
}
#[inline]
pub(crate) unsafe fn u_pg_alloc_rs(
    cx: *mut sift_abi::HostMemCtx,
    old: *mut u8,
    ob: usize,
    nb: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, sift_host::SiftError> {
    crate::scope::leaf::call_host_init(core::ptr::null_mut(), |out, err| {
        let p = unsafe { u_pg_alloc(cx, old.cast(), ob, nb, align, zero, err) };
        if p.is_null() {
            status_from_err(err)
        } else {
            *out = p.cast();
            SiftStatus::Ok
        }
    })
}
#[inline]
pub(crate) unsafe fn u_pg_mcxt_create_rs(
    parent: *mut sift_abi::HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<*mut sift_abi::HostMemCtx, sift_host::SiftError> {
    crate::scope::leaf::call_host_init(core::ptr::null_mut(), |out, err| {
        let p = unsafe { crate::pg::externs::sift_f2agg_mcxt_create(parent, name.as_ptr(), err) };
        if p.is_null() {
            status_from_err(err)
        } else {
            *out = p;
            SiftStatus::Ok
        }
    })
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
#[derive(Copy, Clone, Debug, Default)]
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
    pub path: *mut sift_abi::PgList,
    pub length: bool,
    pub ileaf: bool,
    pub _pad4: [u8; 6],
    pub numeric_match: *const sift_abi::handles::Const,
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
    pub arr: *mut sift_abi::handles::ExprState,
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
    pub path_bounds: *mut sift_abi::PgList,
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub host: *mut sift_abi::HostRel,
    pub table: bool,
    pub _pad0: [u8; 7],
    pub stats: *mut CSiftAggScanStats,
    pub vet: sift_pg_agg_exec::scan::vet::CSiftAggVet,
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
    pub estate: *mut sift_abi::PgExecutorState,
    pub econtext: *mut sift_abi::PgExprContext,
    pub hrow: *mut sift_abi::HostSlot,
    pub hqual: *mut sift_abi::handles::ExprState,
    pub probe: *mut c_void,
    pub r#where: CSiftClause,
    pub has_where: bool,
    pub where_flags: bool,
    pub where_preds: bool,
    pub where_empty: bool,
    pub _pad2: [u8; 4],
    pub vqual_exact: *mut sift_abi::PgList,
    pub pre_vet: CSiftClause,
    pub pv_col: [c_int; UN_CLAUSE_MAX_PREDS],
    pub npv_cols: c_int,
    pub _pad3: [u8; 4],
    pub wvecs: *mut *mut CSiftVec,
    pub wcol: *mut c_int,
    pub eev: *mut sift_abi::handles::SiftAggElemEval,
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
    pub snap: *mut sift_abi::HostSnap,
    pub pairs: *mut c_void,
    pub pulled: u32,
    pub seen: u32,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub bcx: *mut sift_abi::HostMemCtx,
    pub rmt: [u8; 112],
    pub ccx: *mut sift_abi::HostMemCtx,
    pub hb: [u8; 56],
    pub elem_kdict: [[CPreaggKeyDict; UN_XELEM_COLS]; UN_XSTREAMS],
    pub mat_cx: *mut sift_abi::HostMemCtx,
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
    pub two_cov: *const CUnnestCoverage,
    pub cov_date_col: c_int,
    pub _pad9: [u8; 4],
    pub cov_cache_gen: u64,
    pub cov_cache_g: u32,
    pub cov_cache_valid: bool,
    pub _pad10: [u8; 3],
    pub cov_cache_entry: *const CSiftTwoGranCov,
    pub _pad_tail: [u8; 48],
}
sift_pg_base::from_zeros!(CUnRun, CUnElemMat, CUNodeInfo);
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
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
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
sift_pg_base::from_zeros!(CScanKeyData);
const _: () = {
    assert!(size_of::<CScanKeyData>() == 72);
    assert!(offset_of!(CScanKeyData, sk_argument) == 64);
};
pub use sift_pg_agg_abi::CSiftAggScanArm;
const _: () = {
    assert!(size_of::<CSiftAggScanArm>() == 40);
    assert!(offset_of!(CSiftAggScanArm, star) == 32);
};
pub use crate::shared::CSiftAggFuseCohort;
const _: () = {
    assert!(size_of::<CSiftAggFuseCohort>() == 720);
};
pub use crate::shared::CUnnestCoverage;
const _: () = {
    assert!(size_of::<CUnnestCoverage>() == 56);
    assert!(offset_of!(CUnnestCoverage, entries) == 24);
};
pub use sift_pg_agg_exec::shared::plan::abi_unnest::CSiftAggInCol;
pub use sift_pg_agg_plan::plan::abi::unnest::{CSiftAggPathBound, CSiftUnColumn, CSiftUnLayout};
const _: () = {
    assert!(size_of::<CSiftAggInCol>() == 40);
};
pub use sift_pg_agg_plan::plan::abi::unnest::CSiftUnArith;
const _: () = {
    assert!(size_of::<CSiftUnArith>() == 32);
};
#[derive(Copy, Clone, Debug)]
pub struct CUHeapIter {
    pub st: *const CUnStream,
    pub it: *mut c_void,
    pub done: bool,
    pub _pad: [u8; 7],
}
pub use crate::shared::CSiftStarPush;
const _: () = {
    assert!(size_of::<CSiftStarPush>() == 72);
    assert!(offset_of!(CSiftStarPush, empty) == 64);
};
pub use sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc;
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
pub use crate::shared::CSiftParPlan;
const _: () = {
    assert!(size_of::<CSiftParPlan>() == 56);
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPgExprHdr {
    pub _pad0: [u8; 16],
    pub restype: u32,
    pub _pad1: [u8; 28],
    pub econtext: *mut sift_abi::PgExprContext,
    pub slot: *mut sift_abi::HostSlot,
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
        _ => crate::host::agg_class_of_oid(typid),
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
        _ => SVEC_DATUM,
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
            return c as i32;
        }
    }
    -1
}
#[inline]
pub fn flag_slot(u: &CUnRun, k: usize) -> usize {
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
        && c.attno < UN_VATT_XFLAG + UN_XTESTS as i32
}
#[inline]
pub fn xdim_key_is_col(xd: &crate::shared::CSiftAggXDim, k: usize) -> bool {
    xd.kx[k] == 0
}
#[inline]
pub fn xdim_key_col(xd: &crate::shared::CSiftAggXDim, k: usize) -> CSiftAggCol {
    let c = CSiftAggCol {
        src: xd.fsrc[k],
        attno: xd.fatt[k],
        typid: xd.ftype[k],
        dim: xd.fdim[k],
        slot: xd.fslot[k],
        ..Default::default()
    };
    c
}
#[inline]
pub fn spec_nvec(s: &CSiftAggSpec) -> usize {
    let mut at = 2 * s.naggs;
    for i in 0..(s.naggs.max(0) as usize) {
        at += unsafe { (*s.agg.add(i)).nxcols };
    }
    let f = if s.nfcols > 0 { s.nfcols } else { 0 };
    (at + f).max(0) as usize
}
#[inline]
pub fn spec_key_bin(s: &CSiftAggSpec, k: c_int) -> Option<&crate::shared::CSiftAggBin> {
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
pub use crate::shared::make_str_view;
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
#[inline]
pub fn make_col_keys(
    sch: &CSiftColSchema,
    first: *const c_int,
    idesc: *mut sift_pg_table::types::CSiftF2Store,
    bare_bytea: bool,
    whole_jsonb: bool,
) -> crate::shared::CColKeys {
    crate::shared::CColKeys {
        defs: sch.cols.cast(),
        ndefs: sch.ncols,
        first,
        idesc: idesc.cast(),
        bare_bytea,
        whole_jsonb,
        infix: false,
        key_leaf: None,
        key_leaf_arg: core::ptr::null(),
        recheck: false,
    }
}
#[inline]
pub unsafe fn pg_alloc_rs(
    cx: *mut sift_abi::HostMemCtx,
    old: *mut u8,
    old_sz: usize,
    sz: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, sift_host::SiftError> {
    crate::scope::leaf::call_host_init(core::ptr::null_mut(), |out, err| {
        let p = unsafe { u_pg_alloc(cx, old.cast(), old_sz, sz, align, zero, err) };
        if p.is_null() {
            status_from_err(err)
        } else {
            *out = p.cast();
            SiftStatus::Ok
        }
    })
}
#[inline]
pub unsafe fn pg_alloc_slice<T>(
    cx: *mut sift_abi::HostMemCtx,
    count: usize,
    zero: bool,
) -> Result<*mut T, sift_host::SiftError> {
    let bytes = count
        .checked_mul(size_of::<T>())
        .ok_or_else(|| sift_host::SiftError::oom("allocation size overflow", ""))?;
    unsafe { pg_alloc_rs(cx, core::ptr::null_mut(), 0, bytes, 0, zero) }.map(|p| p.cast())
}
#[inline]
pub unsafe fn pg_rel_meta_query(
    host: *mut c_void,
    mut store: *const sift_pg_table::types::CSiftF2Store,
    open_store: bool,
) -> Result<
    (
        *const sift_pg_table::types::CSiftF2Store,
        *mut sift_pg_table::types::CSiftF2Store,
        bool,
        c_int,
    ),
    sift_host::SiftError,
> {
    let (mut td, mut hdrless, mut natts) = (core::ptr::null_mut(), false, 0i32);
    unsafe {
        u_pg_rel_meta(
            host,
            &mut store,
            open_store,
            &mut td,
            &mut hdrless,
            &mut natts,
        )
    }?;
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
#[inline]
pub unsafe fn un_rmt_root_cx(u: &CUnRun) -> *mut sift_abi::HostMemCtx {
    unsafe { (*u.rmt.as_ptr().cast::<*mut c_void>().add(1)).cast() }
}
