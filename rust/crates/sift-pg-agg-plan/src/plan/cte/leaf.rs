//! Flat PostgreSQL C-API leaf wrapper + Rust-owned planner state (`FoldedCache`,
//! `JoinOrigins`, `DeferredFence`, `ProbeOnce`, `AdaptiveRouting`) backed by
//! `sift_pg_pl_cte_leaf` in `src/host_pg/agg_plan_pg_pl_cte.c`.

#![cfg(feature = "host-pg")]

use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::snapshot;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_void};
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::PgNode;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;

use sift_host::SiftError;
use sift_plan_ir::pg_ast::PgPtr;

use crate::plan::host::client as ap_host;

#[inline]
pub fn child(node: PgPtr, field: u16) -> PgPtr {
    PgPtr {
        raw: ap_host::field_pointer(node.raw, field),
    }
}

#[inline]
pub fn fd_ptr<T>(p: *const T, id: u16) -> *mut sift_abi::PgNode {
    ap_host::fd_ptr(p.cast(), id)
}

#[inline]
pub fn fd_set_ptr<T, U>(p: *mut T, id: u16, v: *mut U) -> Result<(), SiftError> {
    ap_host::fd_set_ptr(p.cast(), id, v);
    Ok(())
}

#[inline]
pub fn fd_get<T>(p: *const T, id: u16) -> u64 {
    ap_host::fd_get(p.cast(), id)
}

#[inline]
pub fn fd_set<T>(p: *mut T, id: u16, v: u64) -> Result<(), SiftError> {
    ap_host::fd_set(p.cast(), id, v);
    Ok(())
}

#[inline]
pub fn fd_addr(p: *mut sift_abi::PgNode, id: u16) -> *mut sift_abi::PgNode {
    ap_host::fd_addr(p, id)
}

#[inline]
pub fn arr_get(base: *mut sift_abi::PgNode, elem_sz: u64, idx: u64, signed: bool) -> u64 {
    ap_host::arr_rw(base, elem_sz, idx, false, u64::from(signed))
}

#[inline]
pub fn arr_set(
    base: *mut sift_abi::PgNode,
    elem_sz: u64,
    idx: u64,
    val: u64,
) -> Result<(), SiftError> {
    ap_host::arr_rw(base, elem_sz, idx, true, val);
    Ok(())
}

/// Returns `(raw_node_tag, node_kind_ext, plan_kind)`.
#[inline]
pub fn node_tags(n: *mut sift_abi::PgNode) -> (u32, u8, u8) {
    let (raw, ast, plan, _, _) = ap_host::node_tags(n, false);
    (raw, ast, plan)
}

/// Compares two nullable NUL-terminated C string pointers without heap allocation.
#[inline]
pub fn cstr_eq_u64(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> bool {
    if a == b {
        return true;
    }
    let sa = if a.is_null() {
        &[][..]
    } else {
        // SAFETY: `a` is a valid NUL-terminated PG string pointer.
        unsafe { CStr::from_ptr(a.cast::<c_char>()) }.to_bytes()
    };
    let sb = if b.is_null() {
        &[][..]
    } else {
        // SAFETY: `b` is a valid NUL-terminated PG string pointer.
        unsafe { CStr::from_ptr(b.cast::<c_char>()) }.to_bytes()
    };
    sa == sb
}

/// Compares a nullable NUL-terminated C string pointer against a Rust `&str` without allocation.
#[inline]
pub fn cstr_eq_str(a: *mut sift_abi::PgNode, b: &str) -> bool {
    if a.is_null() {
        return b.is_empty();
    }
    // SAFETY: `a` is a valid NUL-terminated PG string pointer.
    unsafe { CStr::from_ptr(a.cast::<c_char>()) }.to_bytes() == b.as_bytes()
}

/// Reads a nullable C string pointer into a stack-backed `SmallStr` (zero heap alloc for PG names).
#[inline]
pub fn small_cstr_u64(p: u64) -> sift_host::SmallStr {
    if p == 0 {
        return sift_host::SmallStr::new();
    }
    // SAFETY: `p` is a valid NUL-terminated PG string pointer.
    let bytes = unsafe { CStr::from_ptr(p as usize as *const c_char) }.to_bytes();
    sift_host::SmallStr::from_str_lossy_bytes(bytes)
}

/// Reads a nullable C string pointer into an owned Rust `String`.
pub fn cstr_u64(p: u64) -> String {
    if p == 0 {
        return String::new();
    }
    // SAFETY: `p` is a valid NUL-terminated PG string pointer.
    let cstr = unsafe { CStr::from_ptr(p as usize as *const c_char) };
    match cstr.to_str() {
        Ok(s) => s.to_owned(),
        Err(_) => cstr.to_string_lossy().into_owned(),
    }
}

/// Runs a closure with a temporary NUL-terminated C string pointer.
pub fn with_cstr<T>(
    s: &str,
    f: impl FnOnce(*mut PgNode) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let bytes = s.as_bytes();
    if bytes.len() < 128 && !bytes.contains(&0) {
        let mut buf = [0u8; 128];
        buf[..bytes.len()].copy_from_slice(bytes);
        return f(buf.as_ptr().cast_mut().cast::<PgNode>());
    }
    let cs = CString::new(s).map_err(|_| SiftError::invalid("interior NUL in planner string"))?;
    f((cs.as_ptr().cast_mut().cast::<c_void>()).cast::<PgNode>())
}

/// Registers a boxed Rust object with PG `CurrentMemoryContext` via `sift_rs_own`.
fn own_in_pg_mcxt<T>(val: T) -> Result<PgPtr, SiftError> {
    unsafe fn drop_box<T>(ptr: *mut sift_abi::PgNode) {
        if !ptr.is_null() {
            // SAFETY: `ptr` came from `Box::into_raw` in `own_in_pg_mcxt`.
            let _ = unsafe { Box::from_raw(ptr.cast::<T>()) };
        }
    }
    let raw = Box::into_raw(Box::new(val));
    let drop_fn = drop_box::<T> as *const ();
    if let Err(e) = pg::own(core::ptr::null_mut(), raw.cast(), drop_fn.cast_mut().cast()) {
        // SAFETY: registration failed; reclaim allocation immediately.
        let _ = unsafe { Box::from_raw(raw) };
        return Err(e);
    }
    Ok(PgPtr { raw: raw.cast() })
}

// =========================================================================
// Rust-owned planner state (replaces C HTAB/struct/static globals)
// =========================================================================

pub static ADAPTIVE_ROUTING_ACTIVE: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn is_adaptive_routing_active() -> bool {
    ADAPTIVE_ROUTING_ACTIVE.load(Ordering::Relaxed)
}

#[derive(Debug, Default)]
pub struct FoldedEntry {
    pub folded: PgPtr,
    pub own_known: u8,
    pub own_raises: u8,
    pub own_pre_scan: u8,
}

#[derive(Debug, Default)]
pub struct FoldedCache {
    pub entries: HashMap<PgPtr, FoldedEntry>,
}

pub fn folded_cache_new() -> Result<PgPtr, SiftError> {
    own_in_pg_mcxt(FoldedCache::default())
}

pub fn with_folded_cache_mut<R>(
    cache_ptr: PgPtr,
    f: impl FnOnce(&mut FoldedCache) -> R,
) -> Option<R> {
    // SAFETY: `cache_ptr` was created by `folded_cache_new` in the active PG memory context.
    unsafe { cache_ptr.raw.cast::<FoldedCache>().as_mut() }.map(f)
}

#[derive(Debug)]
pub struct ScanOriginRs {
    pub id: i32,
    pub cte_id: i32,
    pub rte: PgPtr,
    pub cte: PgPtr,
    pub cte_owner: PgPtr,
    pub cte_ancestors: Vec<PgPtr>,
    pub orig_alias: PgPtr,
}

#[derive(Debug, Default)]
pub struct JoinOriginsRs {
    pub scans: Vec<Box<ScanOriginRs>>,
    pub ctes: Vec<PgPtr>,
    pub queries: Vec<Vec<PgPtr>>,
    pub raising_ctes: HashSet<i32>,
    pub nonempty_quiet_ctes: HashSet<i32>,
    pub quiet_lookups: HashSet<i32>,
}

pub fn join_origins_new() -> Result<PgPtr, SiftError> {
    own_in_pg_mcxt(JoinOriginsRs::default())
}

pub fn join_origins_ref(ptr: PgPtr) -> Option<&'static JoinOriginsRs> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.raw.cast::<JoinOriginsRs>().as_ref() }
}

pub fn with_join_origins_mut<R>(ptr: PgPtr, f: impl FnOnce(&mut JoinOriginsRs) -> R) -> Option<R> {
    // SAFETY: `ptr` was created by `join_origins_new` in the active PG memory context.
    unsafe { ptr.raw.cast::<JoinOriginsRs>().as_mut() }.map(f)
}

#[derive(Debug)]
pub struct DeferredFenceRs {
    pub fence_rtes: PgPtr,
    pub func_exprs: PgPtr,
    pub orig_locs: PgPtr,
}

pub fn deferred_fence_new(rtes: PgPtr, fes: PgPtr, locs: PgPtr) -> Result<PgPtr, SiftError> {
    own_in_pg_mcxt(DeferredFenceRs {
        fence_rtes: rtes,
        func_exprs: fes,
        orig_locs: locs,
    })
}

pub fn deferred_fence_ref(ptr: PgPtr) -> Option<&'static DeferredFenceRs> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` was created by `deferred_fence_new` in the active PG memory context.
    unsafe { (ptr.raw.cast::<DeferredFenceRs>().cast_const()).as_ref() }
}

#[derive(Debug, Default)]
pub struct ProbedRelRs {
    pub first_rel: u64,
    pub shadows: Vec<(u64, u64, u64)>, // (root, rel, shadow)
}

#[derive(Debug, Default)]
pub struct ProbeOnceState {
    pub active: bool,
    pub prev_hook: u64,
    pub mcxt: u64,
    pub subquery_vardata: u64,
    pub subquery_root: u64,
    pub probed: Vec<(u32, ProbedRelRs)>,
}

sift_pg_base::pg_backend_local! {
    pub static PROBE_ONCE: RefCell<ProbeOnceState> = RefCell::new(ProbeOnceState::default());
}

// =========================================================================
// Compact FieldDesc indices (must match `fds[]` in `agg_plan_pg_pl_cte.c`)
// =========================================================================

pub const FD_Q_QUERY_ID: u16 = 0;
pub const FD_Q_CMD_TYPE: u16 = 1;
pub const FD_Q_RTABLE: u16 = 2;
pub const FD_Q_JOINTREE: u16 = 3;
pub const FD_Q_TLIST: u16 = 4;
pub const FD_Q_SETOPS: u16 = 5;
pub const FD_Q_CTES: u16 = 6;
pub const FD_Q_GCLAUSE: u16 = 7;
pub const FD_Q_GSETS: u16 = 8;
pub const FD_Q_GDISTINCT: u16 = 9;
pub const FD_Q_WCLAUSE: u16 = 10;
pub const FD_Q_HAVING: u16 = 11;
pub const FD_Q_DCLAUSE: u16 = 12;
pub const FD_Q_HAS_DIST_ON: u16 = 13;
pub const FD_Q_SCLAUSE: u16 = 14;
pub const FD_Q_LIMIT_CNT: u16 = 15;
pub const FD_Q_LIMIT_OFF: u16 = 16;
pub const FD_Q_LIMIT_OPT: u16 = 17;
pub const FD_Q_HAS_SUBLINKS: u16 = 18;
pub const FD_Q_HAS_AGGS: u16 = 19;
pub const FD_Q_HAS_REC: u16 = 20;
pub const FD_Q_HAS_WIN: u16 = 21;
pub const FD_Q_HAS_SRFS: u16 = 22;
pub const FD_Q_HAS_MOD_CTE: u16 = 23;
pub const FD_Q_ROWMARKS: u16 = 25;
pub const FD_Q_HAS_GROUP_RTE: u16 = 27;

pub const FD_RTE_KIND: u16 = 28;
pub const FD_RTE_RELKIND: u16 = 30;
pub const FD_RTE_INH: u16 = 31;
pub const FD_RTE_LATERAL: u16 = 32;
pub const FD_RTE_SELF_REF: u16 = 33;
pub const FD_RTE_SEC_BARRIER: u16 = 34;
pub const FD_RTE_IN_FROM: u16 = 35;
pub const FD_RTE_JTYPE: u16 = 36;
pub const FD_RTE_CTE_LVL: u16 = 37;
pub const FD_RTE_CTENAME: u16 = 38;
pub const FD_RTE_SUBQUERY: u16 = 39;
pub const FD_RTE_VALUES: u16 = 40;
pub const FD_RTE_FUNCS: u16 = 41;
pub const FD_RTE_TABLEFUNC: u16 = 42;
pub const FD_RTE_TABLESAMPLE: u16 = 43;
pub const FD_RTE_SEC_QUALS: u16 = 44;
pub const FD_RTE_ALIAS: u16 = 45;
pub const FD_RTE_EREF: u16 = 46;
pub const FD_RTE_FUNCORD: u16 = 47;
pub const FD_RTE_COLTYPES: u16 = 48;
pub const FD_RTE_COLTYPMODS: u16 = 49;
pub const FD_RTE_COLCOLLS: u16 = 50;
pub const FD_RTE_JOINALIASVARS: u16 = 51;
pub const FD_RTE_GROUPEXPRS: u16 = 52;

pub const FD_ALIAS_NAME: u16 = 53;
pub const FD_ALIAS_COLNAMES: u16 = 54;
pub const FD_CTE_NAME: u16 = 55;
pub const FD_CTE_MAT: u16 = 56;
pub const FD_CTE_REC: u16 = 57;
pub const FD_CTE_REFCOUNT: u16 = 58;
pub const FD_CTE_QUERY: u16 = 59;
pub const FD_JOIN_LARG: u16 = 60;
pub const FD_JOIN_RARG: u16 = 61;
pub const FD_JOIN_QUALS: u16 = 62;
pub const FD_JOIN_TYPE: u16 = 63;
pub const FD_JOIN_RTI: u16 = 64;
pub const FD_JOIN_ALIAS: u16 = 65;
pub const FD_JOIN_USING: u16 = 66;
pub const FD_FROM_LIST: u16 = 67;
pub const FD_FROM_QUALS: u16 = 68;
pub const FD_RTR_RTI: u16 = 69;
pub const FD_SET_COMBINE_OP: u16 = 70;
pub const FD_SET_COMBINE_ALL: u16 = 71;
pub const FD_SET_COMBINE_LARG: u16 = 72;
pub const FD_SET_COMBINE_RARG: u16 = 73;
pub const FD_SET_COMBINE_COLTYPES: u16 = 74;
pub const FD_SET_COMBINE_COLTYPMODS: u16 = 75;
pub const FD_SET_COMBINE_COLCOLLS: u16 = 76;
pub const FD_TE_EXPR: u16 = 77;
pub const FD_TE_RESNO: u16 = 78;
pub const FD_TE_SGREF: u16 = 80;
pub const FD_TE_RESNAME: u16 = 81;
pub const FD_VAR_LVLSUP: u16 = 84;
pub const FD_VAR_NULLING: u16 = 87;
pub const FD_AGG_LVLSUP: u16 = 92;
pub const FD_AGG_KIND: u16 = 93;
pub const FD_AGG_TYPE: u16 = 94;
pub const FD_AGG_COLLID: u16 = 95;
pub const FD_AGG_DIRECTARGS: u16 = 97;
pub const FD_AGG_FILTER: u16 = 98;
pub const FD_AGG_ORDER: u16 = 99;
pub const FD_AGG_DISTINCT: u16 = 100;
pub const FD_SL_TYPE: u16 = 101;
pub const FD_SL_SUBSELECT: u16 = 102;
pub const FD_SL_TESTEXPR: u16 = 103;
pub const FD_FE_LOC: u16 = 105;
pub const FD_FE_RETTYPE: u16 = 106;
pub const FD_FE_COLLID: u16 = 107;
pub const FD_FE_INCOLLID: u16 = 108;
pub const FD_FE_VARIADIC: u16 = 109;
pub const FD_FE_RETSET: u16 = 110;
pub const FD_FE_ARGS: u16 = 111;
pub const FD_OPER_NO: u16 = 112;
pub const FD_OPER_FUNCID: u16 = 113;
pub const FD_OPER_ARGS: u16 = 114;
pub const FD_OPER_RETSET: u16 = 115;
pub const FD_SCALAR_ARR_OPNO: u16 = 116;
pub const FD_SCALAR_ARR_FUNCID: u16 = 117;
pub const FD_SCALAR_ARR_USEOR: u16 = 118;
pub const FD_SCALAR_ARR_ARGS: u16 = 119;
pub const FD_BOOL_OP: u16 = 120;
pub const FD_BOOL_ARGS: u16 = 121;
pub const FD_BTEST_TYPE: u16 = 122;
pub const FD_BTEST_ARG: u16 = 123;
pub const FD_NTEST_TYPE: u16 = 124;
pub const FD_NTEST_ISROW: u16 = 125;
pub const FD_NTEST_ARG: u16 = 126;
pub const FD_RELABEL_ARG: u16 = 127;
pub const FD_CVIO_ARG: u16 = 128;
pub const FD_CVIO_RETTYPE: u16 = 129;
pub const FD_ACOERCE_ARG: u16 = 130;
pub const FD_FSEL_ARG: u16 = 131;
pub const FD_SUBREF_EXPR: u16 = 132;
pub const FD_COALESCE_ARGS: u16 = 133;
pub const FD_PHV_EXPR: u16 = 134;
pub const FD_PHV_LVLSUP: u16 = 135;
pub const FD_PHV_NULLING: u16 = 136;
pub const FD_GF_LVLSUP: u16 = 137;
pub const FD_CASE_ARG: u16 = 138;
pub const FD_CASE_ARGS: u16 = 139;
pub const FD_CASEW_EXPR: u16 = 140;
pub const FD_ROWCMP_OPNOS: u16 = 141;
pub const FD_RTF_EXPR: u16 = 142;
pub const FD_RTF_PARAMS: u16 = 143;
pub const FD_RTF_COLCNT: u16 = 144;
pub const FD_RTF_COLNAMES: u16 = 145;
pub const FD_RTF_COLTYPES: u16 = 146;
pub const FD_RTF_COLTYPMODS: u16 = 147;
pub const FD_RTF_COLCOLLS: u16 = 148;
pub const FD_WC_PART: u16 = 149;
pub const FD_WC_START: u16 = 150;
pub const FD_WC_END: u16 = 151;
pub const FD_SGC_REF: u16 = 152;
pub const FD_SP_PLAN_ID: u16 = 153;
pub const FD_SP_SL_TYPE: u16 = 154;
pub const FD_SP_NAME: u16 = 155;
pub const FD_SP_ARGS: u16 = 156;
pub const FD_SP_PARPARAM: u16 = 157;
pub const FD_ALTSP_PLANS: u16 = 158;
pub const FD_PSTMT_TREE: u16 = 159;
pub const FD_PSTMT_RTABLE: u16 = 160;
pub const FD_PSTMT_SUBPLANS: u16 = 161;
pub const FD_PLAN_COST: u16 = 162;
pub const FD_PLAN_ROWS: u16 = 163;
pub const FD_PLAN_WIDTH: u16 = 164;
pub const FD_PLAN_PAR_AWARE: u16 = 165;
pub const FD_PLAN_ASYNC: u16 = 166;
pub const FD_PLAN_QUAL: u16 = 167;
pub const FD_PLAN_TLIST: u16 = 168;
pub const FD_PLAN_LEFT: u16 = 169;
pub const FD_PLAN_RIGHT: u16 = 170;
pub const FD_PLAN_INIT: u16 = 171;
pub const FD_PLAN_EXTPARAM: u16 = 172;
pub const FD_SCAN_RELID: u16 = 173;
pub const FD_PJOIN_TYPE: u16 = 174;
pub const FD_PJOIN_QUAL: u16 = 175;
pub const FD_HASH_KEYS: u16 = 176;
pub const FD_HJ_CLAUSES: u16 = 177;
pub const FD_HJ_KEYS: u16 = 178;
pub const FD_MJ_CLAUSES: u16 = 179;
pub const FD_NL_PARAMS: u16 = 180;
pub const FD_PAGG_STRAT: u16 = 181;
pub const FD_PAGG_GSETS: u16 = 182;
pub const FD_WIN_START: u16 = 183;
pub const FD_WIN_END: u16 = 184;
pub const FD_RES_CONSTQUAL: u16 = 185;
pub const FD_SUBQ_SUBPLAN: u16 = 186;
pub const FD_CTESCAN_ID: u16 = 187;
pub const FD_IDX_ID: u16 = 188;
pub const FD_IDX_QUAL: u16 = 189;
pub const FD_IDX_ORDERBY: u16 = 190;
pub const FD_IDXONLY_ID: u16 = 191;
pub const FD_IDXONLY_QUAL: u16 = 192;
pub const FD_IDXONLY_ORDERBY: u16 = 193;
pub const FD_CSCAN_PLANS: u16 = 194;
pub const FD_CSCAN_RELIDS: u16 = 195;
pub const FD_CSCAN_EXPRS: u16 = 196;
pub const FD_APP_PLANS: u16 = 197;
pub const FD_MAPP_PLANS: u16 = 198;
pub const FD_BAND_PLANS: u16 = 199;
pub const FD_BOR_PLANS: u16 = 200;
pub const FD_FSCAN_FUNCS: u16 = 201;
pub const FD_SORT_NCOLS: u16 = 202;
pub const FD_SORT_OPS: u16 = 203;
pub const FD_SORT_COLIDX: u16 = 204;
pub const FD_ISORT_SORT: u16 = 205;
pub const FD_PINFO_PARENT: u16 = 206;
pub const FD_PINFO_PARSE: u16 = 207;
pub const FD_PINFO_LEVEL: u16 = 208;
pub const FD_PINFO_RTES: u16 = 209;
pub const FD_PINFO_RELS: u16 = 210;
pub const FD_PINFO_NRELS: u16 = 211;
pub const FD_REL_RELID: u16 = 212;
pub const FD_REL_RELIDS: u16 = 213;
pub const FD_REL_NOTNULL: u16 = 214;
pub const FD_REL_MAXATT: u16 = 216;
pub const FD_REL_IDXLIST: u16 = 217;
pub const FD_IDXOPT_PRS: u16 = 218;
pub const FD_IDXOPT_KEYS: u16 = 219;
pub const FD_IDXOPT_NCOLS: u16 = 220;
pub const FD_IDXOPT_NKEYCOLS: u16 = 221;
pub const FD_IDXOPT_OPFAM: u16 = 222;
pub const FD_IDXOPT_SORTOPFAM: u16 = 223;
pub const FD_IDXOPT_INDPRED: u16 = 224;
pub const FD_IDXOPT_UNIQUE: u16 = 225;
pub const FD_VSD_REL: u16 = 226;
pub const FD_MEMO_WITHQ: u16 = 227;
pub const FD_CR_SCANNABLE: u16 = 228;
pub const FD_CR_MAT_AGG: u16 = 229;
pub const FD_CR_INLINED: u16 = 230;
pub const FD_CR_COPIES: u16 = 231;
pub const FD_CR_EXP_COPIES: u16 = 232;
pub const FD_CR_BODY_COPIES: u16 = 233;
pub const FD_CR_RAISES_BELOW: u16 = 234;
pub const FD_CR_RAISES: u16 = 235;
pub const FD_CR_DEPS: u16 = 236;
pub const FD_CC_READ: u16 = 237;
pub const FD_CC_COPIES: u16 = 238;
pub const FD_CW_PROOF_CX: u16 = 239;
pub const FD_CW_FOLDED_CACHE: u16 = 240;
pub const FD_SW_REWRITE: u16 = 241;
pub const FD_AP_ROOT: u16 = 242;
pub const FD_AP_REL: u16 = 243;
pub const FD_AP_RELID: u16 = 244;
pub const FD_AP_IS_TABLE: u16 = 245;
pub const FD_AP_INDEX: u16 = 246;
pub const FD_AP_COLREL: u16 = 247;
pub const FD_AP_OPS: u16 = 248;
pub const FD_AP_SCH: u16 = 249;
pub const FD_AP_TAB_ATT: u16 = 251;
pub const FD_AP_XSEED: u16 = 252;
pub const FD_AP_ELEM_REL: u16 = 253;
pub const FD_AP_SPEC: u16 = 254;
pub const FD_AP_UNMATCHED_NULL: u16 = 255;
pub const FD_AP_PG_DERIVE: u16 = 256;
pub const FD_AP_DERIVE_RAISES: u16 = 257;
pub const FD_AP_MEMBERS: u16 = 258;
pub const FD_AP_NUM_PATHS: u16 = 259;
pub const FD_AP_PAIR_DOC: u16 = 260;
pub const FD_AP_WHY: u16 = 261;
pub const FD_AP_WHY_AT: u16 = 262;
pub const FD_AP_GEN: u16 = 263;
pub const FD_AP_GEN_LOADED: u16 = 264;
pub const FD_COL_ATTNO: u16 = 265;
pub const FD_COL_TYPID: u16 = 266;
pub const FD_COL_JLEAF: u16 = 268;
pub const FD_COL_JMEMBER: u16 = 269;
pub const FD_COL_JSONB_CAST: u16 = 270;
pub const FD_SPEC_JMEMBERS: u16 = 271;
pub const FD_SPEC_GEN_WRITTEN: u16 = 272;
pub const FD_SPEC_GENREF: u16 = 273;
pub const FD_EXT_UNNEST: u16 = 274;
pub const FD_EXT_NDIMS: u16 = 275;
pub const FD_EXT_SERIES_LO: u16 = 276;
pub const FD_EXT_RESID: u16 = 277;
pub const FD_EXT_KEXPR: u16 = 278;
pub const FD_EXT_JEXPR: u16 = 279;
pub const FD_EXT_ELEM_FN: u16 = 280;
pub const FD_EXT_ELEM_LEFT: u16 = 281;
pub const FD_EXT_ELEM_SEMI: u16 = 282;
pub const FD_EXT_ELEM_KEY: u16 = 283;
pub const FD_EXT_ELEM_ATTNO: u16 = 284;
pub const FD_SCH_NATTS: u16 = 285;
pub const FD_SCH_ATTS: u16 = 286;
pub const FD_SCH_LEAVES: u16 = 287;
pub const FD_SCH_ATT_FIRST: u16 = 288;
pub const FD_SCH_ATT_NLEAVES: u16 = 289;
pub const FD_SCH_ATT_OPFAM: u16 = 290;
pub const FD_COLREL_JSON: u16 = 291;
pub const FD_XDIM_MODE: u16 = 292;
pub const FD_XDIM_FIRST_ROW: u16 = 293;
pub const FD_XDIM_PROBED: u16 = 294;
pub const FD_CTE_COLNAMES: u16 = 295;
pub const FD_CTE_COLTYPES: u16 = 296;
pub const FD_CTE_COLTYPMODS: u16 = 297;
pub const FD_CTE_COLCOLLS: u16 = 298;
pub const FD_CTE_LOC: u16 = 299;
pub const FD_EXT_DIM: u16 = 300;
pub const FD_EXT_ON: u16 = 301;
pub const FD_SL_LOC: u16 = 307;
pub const FD_NTEST_LOC: u16 = 308;
pub const FD_CTEST_TYPID: u16 = 309;
pub const FD_CTEST_TYPMOD: u16 = 310;
pub const FD_CTEST_COLL: u16 = 311;
pub const FD_IDXOPT_HYPO: u16 = 312;
pub const FD_COLREL_SCHEMA: u16 = 313;
pub const FD_COLREL_FIRST: u16 = 314;
pub const FD_COLREL_NLEAVES: u16 = 315;
pub const FD_COLREL_STALE: u16 = 316;

// Extended node_kind constants (match `node_tags[]`)
pub const NK_QUERY: u8 = 1;
pub const NK_RTR: u8 = 2;
pub const NK_FROM: u8 = 3;
pub const NK_JOIN: u8 = 4;
pub const NK_SETOP: u8 = 5;
pub const NK_VAR: u8 = 6;
pub const NK_CONST: u8 = 7;
pub const NK_PARAM: u8 = 8;
pub const NK_OP: u8 = 9;
pub const NK_FUNC: u8 = 10;
pub const NK_NULLTEST: u8 = 11;
pub const NK_BOOL: u8 = 12;
pub const NK_BOOLTEST: u8 = 13;
pub const NK_SAOP: u8 = 14;
pub const NK_SUBLINK: u8 = 15;
pub const NK_RELABEL: u8 = 16;
pub const NK_AGGREF: u8 = 17;
pub const NK_COALESCE: u8 = 18;
pub const NK_TE: u8 = 19;
pub const NK_LIST: u8 = 20;
pub const NK_PHV: u8 = 21;
pub const NK_GF: u8 = 22;
pub const NK_RTE: u8 = 23;
pub const NK_CTE: u8 = 25;
pub const NK_RTF: u8 = 26;
pub const NK_SUBPLAN: u8 = 27;
pub const NK_ALTSUBPLAN: u8 = 28;
pub const NK_WINFUNC: u8 = 29;
pub const NK_CASE: u8 = 30;
pub const NK_CASETEST: u8 = 32;
pub const NK_CVIO: u8 = 33;
pub const NK_CDOMAIN: u8 = 34;
pub const NK_ACOERCE: u8 = 35;
pub const NK_FSEL: u8 = 36;
pub const NK_SUBREF: u8 = 37;
pub const NK_DISTINCT: u8 = 38;
pub const NK_NULLIF: u8 = 39;
pub const NK_ROWCMP: u8 = 40;
pub const NK_SQLVAL: u8 = 41;

// PG enum constants (verified against PG 17/18/19 headers)
pub use sift_pg_agg_exec::abi::par::PG_CMD_SELECT;
pub use sift_pg_agg_exec::abi::par::PG_RTE_RELATION;
pub const PG_RTE_SUBQUERY: u64 = 1;
pub const PG_RTE_JOIN: u64 = 2;
pub use sift_pg_agg_exec::abi::par::PG_RTE_FUNCTION;
pub const PG_RTE_TABLEFUNC: u64 = 4;
pub const PG_RTE_VALUES: u64 = 5;
pub use sift_pg_agg_exec::abi::par::PG_RTE_CTE;
pub const PG_RTE_NAMEDTUPLESTORE: u64 = 7;
pub const PG_RTE_RESULT: u64 = 8;
pub const PG_RTE_GROUP: u64 = 9;

pub const PG_JOIN_INNER: u64 = 0;
pub const PG_JOIN_LEFT: u64 = 1;
pub const PG_JOIN_FULL: u64 = 2;
pub const PG_JOIN_RIGHT: u64 = 3;
pub const PG_JOIN_SEMI: u64 = 4;
pub const PG_JOIN_ANTI: u64 = 5;

pub const PG_CTE_MAT_DEFAULT: u64 = 0;
pub const PG_CTE_MAT_ALWAYS: u64 = 1;
pub const PG_CTE_MAT_NEVER: u64 = 2;

pub const PG_SL_EXISTS: u64 = 0;
pub const PG_SL_ALL: u64 = 1;
pub const PG_SL_ANY: u64 = 2;
pub const PG_SL_EXPR: u64 = 4;
pub const PG_SL_ARRAY: u64 = 6;
pub const PG_SL_CTE: u64 = 7;

pub const PG_BOOL_AND: u64 = 0;
pub const PG_BOOL_OR: u64 = 1;
pub const PG_BOOL_NOT: u64 = 2;

pub const PG_NTEST_IS_NULL: u64 = 0;
pub const PG_NTEST_IS_NOT_NULL: u64 = 1;

pub const PG_BTEST_IS_TRUE: u64 = 0;
pub const PG_BTEST_IS_FALSE: u64 = 2;

pub const PG_SET_COMBINE_UNION: u64 = 1;
pub use crate::plan::consts::PG_LIMIT_COUNT_WORD as PG_LIMIT_COUNT;
pub const PG_AGG_PLAIN: u64 = 0;
pub const PG_AGG_SORTED: u64 = 1;
pub use sift_pg_agg_exec::abi::par::PG_AGGKIND_NORMAL;
pub const PG_RELKIND_RELATION: u64 = b'r' as u64;
pub const PG_RELKIND_PARTITIONED: u64 = b'p' as u64;
pub const PG_RELKIND_FOREIGN: u64 = b'f' as u64;

pub use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE_WORD as QTW_EXAMINE_RTES_BEFORE;
pub use crate::plan::consts::QTW_IGNORE_CTE_SUBQUERIES;
pub use crate::plan::consts::QTW_IGNORE_JOINALIASES;
pub use crate::plan::consts::QTW_IGNORE_RANGE_TABLE;
pub use crate::plan::consts::QTW_IGNORE_RT_SUBQUERIES;

pub const PG_GSET_EMPTY: u64 = 0;
pub const PG_GSET_SIMPLE: u64 = 1;
pub const PG_GSET_SETS: u64 = 4;

pub const PG_HEAP_AM_OID: u64 = 2;
pub const PG_BTREE_AM_OID: u64 = 403;

// PG fmgroids constants (verified against PG utils/fmgroids.h)
pub use crate::abi::consts::F_DATE_TIMESTAMP;
pub use crate::abi::consts::F_DATE_TIMESTAMPTZ;
pub use crate::abi::consts::F_TIMESTAMP_DATE;
pub use crate::abi::consts::F_TIMESTAMPTZ_DATE;
pub const F_TIMESTAMP_TIMESTAMPTZ: u32 = 2027;
pub const F_TIMESTAMPTZ_TIMESTAMP: u32 = 2028;
pub use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMP;
pub use crate::abi::consts::F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
pub use crate::plan::consts::F_DATE_PL_INTERVAL;
pub const F_DATE_MI_INTERVAL: u32 = 2072;
pub use crate::plan::consts::F_INTERVAL_PL_DATE;
pub use crate::plan::consts::F_INTERVAL_PL_TIMESTAMPTZ;
pub use crate::plan::consts::F_TIMESTAMPTZ_MI_INTERVAL;
pub use crate::plan::consts::F_TIMESTAMPTZ_PL_INTERVAL;
pub const F_GENERATE_SERIES_INT4_INT4: u32 = 1067;
pub const F_GENERATE_SERIES_INT4_INT4_INT4: u32 = 1066;
pub const F_GENERATE_SERIES_INT8_INT8: u32 = 1069;
pub const F_GENERATE_SERIES_INT8_INT8_INT8: u32 = 1068;
pub const F_GENERATE_SERIES_NUMERIC_NUMERIC: u32 = 3260;
pub const F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC: u32 = 3259;
pub const F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL: u32 = 938;
pub const F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL: u32 = 939;
pub use crate::plan::consts::F_INT2_JSONB;
pub use crate::plan::consts::F_INT4_JSONB;
pub use crate::plan::consts::F_INT8_JSONB;
pub use crate::plan::consts::F_UNNEST_ANYARRAY;

// Sift agg virtual attribute / derive constants
pub const PL_IXPR_VATT: i32 = 1 << 13;
pub const PL_JVIRT_VATT: i32 = 3 << 13;
pub const PL_JMEMBER_VATT: i32 = PL_JVIRT_VATT + 7 * 1024;
pub const PL_MAX_JMEMBERS: usize = ((i16::MAX as i32 - PL_JMEMBER_VATT) / 2) as usize;
pub const PL_SCALE_DATUM: i32 = -1;
pub const PL_SVD_NUM_EXPR: u64 = 6;
pub const PL_SAGG_E_EACH: i32 = 7;
pub const PL_MAX_TUPLE_ATTR: i16 = 1600;
pub const PL_DEFAULT_COLLATION_OID: u32 = 100;
pub const PL_FIRST_NORMAL_OID: u32 = 16384;

#[inline]
pub fn p_list_len(l: *mut sift_abi::PgNode) -> usize {
    ap_host::list_length(l.cast()) as usize
}

#[inline]
pub fn p_list_nth(l: *mut sift_abi::PgNode, i: usize) -> *mut PgNode {
    ap_host::list_ptr(l.cast(), i as i64).cast::<PgNode>()
}

#[inline]
pub fn p_list_nth_int(l: *mut sift_abi::PgNode, i: usize) -> i32 {
    crate::plan::host::client::list_int(l.cast(), i as i64) as i32
}

#[inline]
pub fn p_list_nth_oid(l: *mut sift_abi::PgNode, i: usize) -> u32 {
    crate::plan::host::client::list_oid(l.cast(), i as i64) as u32
}

#[inline]
pub fn p_lappend(l: u64, v: u64) -> Result<u64, SiftError> {
    expressions::append(pg_ptr(l), pg_ptr(v)).map(ptr_u)
}

#[inline]
pub fn p_list_append_unique_ptr(
    l: *mut PgNode,
    v: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    (expressions::append_unique(PgPtr::new(l), pg_ptr(v)).map(|p: PgPtr| p.raw.cast::<c_void>()))
        .map(|p| p.cast())
}

#[inline]
pub fn p_list_member_ptr(l: *mut PgNode, v: *mut PgNode) -> bool {
    ap_host::contains_ptr(PgPtr::new(l).raw.cast(), PgPtr::new(v).raw.cast()) != 0
}

#[inline]
pub fn p_list_free(l: *mut sift_abi::PgNode) {
    if !l.is_null() {
        let _ = pg::free_list(l);
    }
}

#[inline]
pub fn p_bms_free(b: *mut sift_abi::PgNode) {
    if !b.is_null() {
        let _ = pg::bms_free(b);
    }
}

#[inline]
pub fn p_bms_member(b: *mut PgNode, x: i32) -> bool {
    crate::plan::bridge::pg_ast::bms_member(PgPtr::new(b), x)
}

#[inline]
pub fn p_bms_empty(b: *mut sift_abi::PgNode) -> bool {
    b.is_null()
}

#[inline]
pub fn p_bms_add(b: *mut PgNode, x: i32) -> Result<u64, SiftError> {
    expressions::bitmap_add(PgPtr::new(b), x as u64).map(ptr_u)
}

pub fn p_bms_members(b: *mut PgNode) -> Vec<u32> {
    crate::plan::bridge::pg_ast::bms_members(PgPtr::new(b))
}

#[inline]
pub fn p_list_slice<'a>(l: *mut sift_abi::PgNode) -> &'a [u64] {
    ap_host::ptr_list_slice(l.cast())
}

pub fn p_list_vec(l: *mut sift_abi::PgNode) -> Vec<u64> {
    ap_host::ptr_list_vec(l.cast())
}

pub fn p_ptrs_to_list(ptrs: &[u64]) -> Result<u64, SiftError> {
    ptrs.iter().try_fold(0, |list, &elem| p_lappend(list, elem))
}

pub fn pg_is_18_plus() -> bool {
    snapshot::immutable_tags().pg_version >= 180_000
}

pub fn p_list_make2(a: *mut sift_abi::PgNode, b: u64) -> Result<u64, SiftError> {
    p_ptrs_to_list(&[(a) as usize as u64, b])
}

pub fn p_list_make3(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    p_ptrs_to_list(&[
        (a) as usize as u64,
        (b) as usize as u64,
        (c) as usize as u64,
    ])
}

pub fn p_list_make4(
    a: *mut sift_abi::PgNode,
    b: u64,
    c: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    p_ptrs_to_list(&[
        (a) as usize as u64,
        b,
        (c) as usize as u64,
        (d) as usize as u64,
    ])
}

pub fn p_list_make5(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    c: u64,
    d: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    p_ptrs_to_list(&[
        (a) as usize as u64,
        (b) as usize as u64,
        c,
        (d) as usize as u64,
        (e) as usize as u64,
    ])
}
