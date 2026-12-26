//! Planner cost extraction, ordered/address path generation, and rel-info hooks
//! for Format 1 AM scan (`src/host_pg/f1_leaf_a1.c` op 1 + `f1_leaf_a3.c`).

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_is_scope_journal;
use crate::r3_col_ffi::scope_make::sift_rs_scope_journal_managed;
use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::keycols::sift_col_list_has;
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, index_close, index_open, list_free,
    list_len, list_nth_ptr, mcxt_switch, opt_str, palloc_cur, pstrdup,
};
use crate::r3_f1_bm_ffi::root::rel_cache::leaf_cache_entry;
use crate::r3_f1_ws_ffi::amscan::cost_ranges::{
    CostPlanInC, CostQualC, sift_rs_col_amcostestimate,
};
use crate::r3_f1_ws_ffi::amscan::ordered::sift_col_ordered_type;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_tbl2_ffi::col_am_preds::sift_rs_col_handed_sel;
use crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_plan_memo;

use crate::abi::consts::{RELOPT_BASEREL, SIFT_FORMAT_MAJOR};
use crate::agg_plan_pl_rest_ffi::abi::COL_STRAT_LIKE;
use crate::f2_source::consts::SIFT_FORMAT2_MAJOR;
use crate::r3_f1_bm_ffi::f1_engine::{
    BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL,
};
use crate::r3_f1_bm_ffi::pg_req_a::{
    F1A_ANYELEMENTOID as ANYELEMENTOID, F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO,
    F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_INDEX_PATH as TAG_INDEX_PATH, F1A_TAG_LIST as TAG_LIST,
    F1A_TAG_NULL_TEST as TAG_NULL_TEST, F1A_TAG_OP_EXPR as TAG_OP_EXPR,
    F1A_TAG_RELABEL as TAG_RELABEL, F1A_TAG_SAO_EXPR as TAG_SAO_EXPR, F1A_TAG_VAR as TAG_VAR,
};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};

const COL_STRAT_STARTS_WITH: i32 = 8;
const SIFT_COST_COL_US_PER_UNIT: f64 = 1.75;
const F1_CGORD_OL_WHOLE: u8 = 1;

#[derive(Copy, Clone)]
struct SetMemoEntry {
    arr: *mut u8,
    arr_sz: usize,
    keys: *mut i64,
    nkeys: c_int,
}

impl Default for SetMemoEntry {
    fn default() -> Self {
        Self {
            arr: ptr::null_mut(),
            arr_sz: 0,
            keys: ptr::null_mut(),
            nkeys: 0,
        }
    }
}

struct SetMemoState {
    entries: [SetMemoEntry; 4],
    used: usize,
    memo_plan: u64,
}

thread_local! {
    static SET_MEMO: RefCell<SetMemoState> = RefCell::new(SetMemoState {
        entries: [SetMemoEntry::default(); 4],
        used: 0,
        memo_plan: 0,
    });
}

#[derive(Copy, Clone)]
pub(super) struct CostEnv {
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub enable_col_scan: bool,
    pub enable_agg: bool,
    pub col_am_oid: u32,
}

pub(super) unsafe fn cost_env() -> CostEnv {
    let mut r = SiftF1APgReq::sub(0).i(1, 5);
    // SAFETY: reads planner GUC values and `sift_col_am_oid()`.
    unsafe { call1_infallible(0, &mut r) };
    CostEnv {
        seq_page_cost: r.f64s[0],
        cpu_tuple_cost: r.f64s[1],
        cpu_index_tuple_cost: r.f64s[2],
        cpu_operator_cost: r.f64s[3],
        enable_col_scan: r.b[0],
        enable_agg: r.b[1],
        col_am_oid: r.u32s[0],
    }
}

pub(super) unsafe fn is_scope_journal_rel(rel: *mut c_void) -> Result<bool, SiftError> {
    let rk = unsafe { opt_str(rel, 0) };
    let mut rc = SiftF1APgReq::sub(1).i(1, 0).i(2, 6).p(0, rel);
    // SAFETY: reads `sift_col_options_connect(rel)` via `f1_leaf_a2.c`.
    unsafe { f1a2_try(0, &mut rc)? };
    let conn = rc.p[1].cast::<c_char>();
    // SAFETY: `rk` and `conn` are valid NUL-terminated strings or null.
    Ok(unsafe { sift_rs_col_is_scope_journal(rk, conn) })
}

pub(super) unsafe fn scope_journal_managed(oid: u32) -> Result<bool, SiftError> {
    let mut out = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_scope_journal_managed` runs in Rust under `ffi_guard!`.
    let st = unsafe { sift_rs_scope_journal_managed(oid, &mut out, &mut eb) };
    check_host_st(st, &eb)?;
    Ok(out)
}

pub(super) unsafe fn bms_op_ptr(
    w: i32,
    a: *mut c_void,
    b: *mut c_void,
    x: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF1APgReq::sub(3).i(1, 1).i(2, w).p(0, a).p(1, b).i(3, x);
    // SAFETY: runs PG bms/list op under `SIFT_HOST_TRY`.
    unsafe { call1(1, &mut r)? };
    Ok(r.p[2])
}

pub(super) unsafe fn bms_op_bool(w: i32, a: *mut c_void, b: *mut c_void, x: i32) -> bool {
    let mut r = SiftF1APgReq::sub(3).i(1, 1).i(2, w).p(0, a).p(1, b).i(3, x);
    // SAFETY: infallible PG bms predicate.
    unsafe { call1_infallible(1, &mut r) };
    r.b[0]
}

pub(super) unsafe fn bms_next(bms: *mut c_void, prev: i32) -> i32 {
    let mut r = SiftF1APgReq::sub(3).i(1, 1).i(2, 8).p(0, bms).i(3, prev);
    // SAFETY: calls `bms_next_member`.
    unsafe { call1_infallible(1, &mut r) };
    r.i32s[4]
}

pub(super) unsafe fn pull_varattnos(
    bm: *mut c_void,
    node: *mut c_void,
    varno: u32,
) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF1APgReq::sub(3).i(1, 0).p(0, bm).p(1, node).u(0, varno);
    // SAFETY: invokes `pull_varattnos` under `SIFT_HOST_TRY`.
    unsafe { call1(1, &mut r)? };
    Ok(r.p[0])
}

pub(super) unsafe fn node_inspect(node: *mut c_void) -> SiftF1APgReq {
    let mut r = SiftF1APgReq::sub(1).i(1, 0).p(0, node);
    // SAFETY: reads PG `Node` tag and payload fields.
    unsafe { call1_infallible(1, &mut r) };
    r
}

pub(super) unsafe fn pg_oid_query(
    w: i32,
    u0: u32,
    u2: u32,
    i3: i32,
    p0: *mut c_void,
) -> Result<u32, SiftError> {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 3)
        .i(2, w)
        .u(0, u0)
        .u(2, u2)
        .i(3, i3)
        .p(0, p0);
    // SAFETY: calls PG opclass/opfamily/exprType leaf under `SIFT_HOST_TRY`.
    unsafe { call1(1, &mut r)? };
    Ok(r.u32s[1])
}

pub(super) unsafe fn pg_bool_query(
    w: i32,
    p0: *mut c_void,
    p1: *mut c_void,
) -> Result<bool, SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 2).i(2, w).p(0, p0).p(1, p1);
    // SAFETY: calls PG planner predicate under `SIFT_HOST_TRY`.
    unsafe { call1(1, &mut r)? };
    Ok(r.b[0])
}

unsafe fn sorted_keys(const_datum: u64, et: u32) -> Result<(*mut i64, c_int), SiftError> {
    let mut plan: u64 = 0;
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: calls `sift_rs_col_plan_memo`.
    let st = unsafe { sift_rs_col_plan_memo(&mut plan, &mut cx, &mut eb) };
    check_host_st(st, &eb)?;

    let mut ra = SiftF1APgReq::sub(2)
        .i(1, 0)
        .u64v(0, const_datum)
        .b(0, false);
    // SAFETY: detoasts array header to inspect `VARSIZE`.
    unsafe { call1(1, &mut ra)? };
    let arr_ptr = ra.p[1].cast::<u8>();
    let arr_sz = ra.u32s[1] as usize;

    if !cx.is_null() {
        let hit = SET_MEMO.with(|cell| {
            let mut st = cell.borrow_mut();
            if plan != st.memo_plan {
                st.used = 0;
                st.memo_plan = plan;
            }
            for i in 0..st.used {
                let e = st.entries[i];
                if e.arr_sz == arr_sz
                    && unsafe {
                        core::slice::from_raw_parts(e.arr, arr_sz)
                            == core::slice::from_raw_parts(arr_ptr, arr_sz)
                    }
                {
                    return Some((e.keys, e.nkeys));
                }
            }
            None
        });
        if let Some(pair) = hit {
            return Ok(pair);
        }
    }

    let mut rd = SiftF1APgReq::sub(2).i(1, 0).u64v(0, const_datum).b(0, true);
    // SAFETY: deconstructs array under `SIFT_HOST_TRY`.
    unsafe { call1(1, &mut rd)? };
    let el = rd.p[2].cast::<usize>();
    let nl = rd.p[3].cast::<bool>();
    let n = rd.i32s[3].max(0) as usize;

    let alloc_cx = if !cx.is_null() {
        cx
    } else {
        unsafe { crate::r3_f1_bm_ffi::root::a3_ops::cur_mcxt() }
    };
    let old = unsafe { mcxt_switch(alloc_cx) };
    let vals_res = unsafe { palloc_cur(n.max(1) * size_of::<i64>(), false) };
    unsafe { mcxt_switch(old) };
    let vals = vals_res?.cast::<i64>();

    let mut m = 0usize;
    for j in 0..n {
        // SAFETY: `j < n`.
        if !unsafe { *nl.add(j) } {
            let d = unsafe { *el.add(j) };
            let v = match et {
                INT2OID => (d as i16) as i64,
                INT4OID | DATEOID => (d as i32) as i64,
                _ => d as i64,
            };
            // SAFETY: `m < n`.
            unsafe { *vals.add(m) = v };
            m += 1;
        }
    }
    if m > 1 {
        // SAFETY: `vals` has `m` initialized elements.
        unsafe { core::slice::from_raw_parts_mut(vals, m) }.sort_unstable();
    }
    let mut rt = SiftF1APgReq::sub(0).i(1, 6).i(2, 4);
    // SAFETY: increments `sift_col_key_sorts` under `SIFT_TESTING`.
    unsafe { call1_infallible(0, &mut rt) };

    if !cx.is_null() {
        let need_save = SET_MEMO.with(|cell| cell.borrow().used < 4);
        if need_save {
            let old2 = unsafe { mcxt_switch(cx) };
            let copy_res = unsafe { palloc_cur(arr_sz, false) };
            unsafe { mcxt_switch(old2) };
            let arr_copy = copy_res?;
            // SAFETY: `arr_ptr` has `arr_sz` bytes.
            unsafe { ptr::copy_nonoverlapping(arr_ptr, arr_copy, arr_sz) };
            SET_MEMO.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.used < 4 {
                    let idx = st.used;
                    st.entries[idx] = SetMemoEntry {
                        arr: arr_copy,
                        arr_sz,
                        keys: vals,
                        nkeys: m as c_int,
                    };
                    st.used += 1;
                }
            });
        }
    }
    Ok((vals, m as c_int))
}

#[allow(clippy::too_many_arguments)]
unsafe fn clause_range(
    root: *mut c_void,
    opfamily: u32,
    clause: *mut c_void,
    lo: &mut i64,
    hi: &mut i64,
    set: &mut *const i64,
    nset: &mut c_int,
) -> Result<bool, SiftError> {
    *lo = i64::MIN;
    *hi = i64::MAX;
    *set = ptr::null();
    *nset = 0;

    let ni = unsafe { node_inspect(clause) };
    let tag = ni.i32s[2];
    if tag != TAG_OP_EXPR && tag != TAG_SAO_EXPR {
        return Ok(false);
    }
    let opno = ni.u32s[0];
    let args = ni.p[1];
    let left = unsafe { list_nth_ptr(args, 0) };
    let right0 = unsafe { list_nth_ptr(args, 1) };
    let mut strat = unsafe { pg_oid_query(6, opno, opfamily, 0, ptr::null_mut())? as i32 };

    let mut re = SiftF1APgReq::sub(0)
        .i(1, 4)
        .p(0, root)
        .p(1, right0)
        .b(0, true);
    // SAFETY: calls `estimate_expression_value`.
    unsafe { call1(1, &mut re)? };
    let right = re.p[2];
    let ri = unsafe { node_inspect(right) };
    if ri.i32s[2] != TAG_CONST || ri.b[0] {
        return Ok(false);
    }
    let ctype = ri.u32s[0];
    let cval = ri.u64s[0];
    let ltype = unsafe { pg_oid_query(1, 0, 0, 0, left)? };
    let rtype = if tag == TAG_OP_EXPR {
        ctype
    } else {
        unsafe { pg_oid_query(2, ctype, 0, 0, ptr::null_mut())? }
    };

    let mut rx = SiftF1APgReq::sub(0)
        .i(1, 5)
        .u(0, ltype)
        .u(1, rtype)
        .b(1, false);
    // SAFETY: calls `xtime_pair`.
    unsafe { call1(1, &mut rx)? };
    if rx.b[0] {
        if tag != TAG_OP_EXPR {
            return Ok(false);
        }
        let mut rxb = SiftF1APgReq::sub(0)
            .i(1, 5)
            .u(0, ltype)
            .u(1, ctype)
            .u64v(0, cval)
            .i(3, strat)
            .b(1, true);
        // SAFETY: calls `xtime_bound`.
        unsafe { call1(1, &mut rxb)? };
        if rxb.i32s[2] != 1 {
            return Ok(false);
        }
        strat = rxb.i32s[3];
        let v = rxb.i64s[0];
        if strat == BT_LESS || strat == BT_LESS_EQUAL || strat == BT_EQUAL {
            *hi = if strat == BT_LESS && v > i64::MIN {
                v - 1
            } else {
                v
            };
        }
        if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
            *lo = if strat == BT_GREATER && v < i64::MAX {
                v + 1
            } else {
                v
            };
        }
        return Ok(true);
    }

    if tag == TAG_OP_EXPR {
        let v = match ctype {
            INT2OID => (cval as i16) as i64,
            INT4OID | DATEOID => (cval as i32) as i64,
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => cval as i64,
            _ => return Ok(false),
        };
        if strat == BT_LESS || strat == BT_LESS_EQUAL || strat == BT_EQUAL {
            *hi = if strat == BT_LESS && v > i64::MIN {
                v - 1
            } else {
                v
            };
        }
        if strat == BT_GREATER || strat == BT_GREATER_EQUAL || strat == BT_EQUAL {
            *lo = if strat == BT_GREATER && v < i64::MAX {
                v + 1
            } else {
                v
            };
        }
        return Ok(true);
    }

    let mut ra = SiftF1APgReq::sub(2).i(1, 0).u64v(0, cval).b(0, false);
    // SAFETY: reads array element type.
    unsafe { call1(1, &mut ra)? };
    let et = ra.u32s[0];
    if strat != BT_EQUAL
        || !matches!(
            et,
            INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        )
    {
        return Ok(false);
    }
    let (keys, nk) = unsafe { sorted_keys(cval, et)? };
    *set = keys;
    *nset = nk;
    Ok(true)
}

unsafe fn prefix_clause(args: *mut c_void, strategy: i32) -> Result<bool, SiftError> {
    if strategy != COL_STRAT_LIKE && strategy != COL_STRAT_STARTS_WITH {
        return Ok(false);
    }
    if unsafe { list_len(args) } != 2 {
        return Ok(false);
    }
    let snd = unsafe { list_nth_ptr(args, 1) };
    let ci = unsafe { node_inspect(snd) };
    if ci.i32s[2] != TAG_CONST || ci.b[0] || ci.u32s[0] != TEXTOID {
        return Ok(false);
    }
    let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, ci.u64s[0]);
    // SAFETY: detoasts text datum.
    unsafe { call1(1, &mut rt)? };
    let len = rt.u32s[0] as usize;
    if len == 0 {
        return Ok(false);
    }
    if strategy == COL_STRAT_STARTS_WITH {
        return Ok(true);
    }
    // SAFETY: `len > 0` so first byte is readable.
    let b0 = unsafe { *rt.p[1].cast::<u8>() };
    Ok(b0 != b'%' && b0 != b'_' && b0 != b'\\')
}

unsafe fn ios_var_columns(ii_r: &SiftF1APgReq, rel_r: &SiftF1APgReq) -> Result<c_int, SiftError> {
    let relid = rel_r.u32s[0];
    let mut used = unsafe { pull_varattnos(ptr::null_mut(), rel_r.p[1], relid)? };
    let nri = unsafe { list_len(rel_r.p[2]) };
    for i in 0..nri {
        let ri = unsafe { list_nth_ptr(rel_r.p[2], i) };
        let mut rri = SiftF1APgReq::sub(1).i(1, 5).i(2, 1).p(0, ri);
        // SAFETY: reads `RestrictInfo.clause`.
        unsafe { call1_infallible(1, &mut rri) };
        used = unsafe { pull_varattnos(used, rri.p[1], relid)? };
    }
    let nk = ii_r.i32s[2];
    let keys = ii_r.p[4].cast::<i16>();
    let colls = ii_r.p[5].cast::<u32>();
    let mut n = 0;
    for col in 0..nk as usize {
        // SAFETY: `col < nk`.
        let (coll, k) = unsafe { (*colls.add(col), *keys.add(col)) };
        if coll != 0
            && unsafe {
                bms_op_bool(
                    5,
                    used,
                    ptr::null_mut(),
                    i32::from(k) - FIRST_LOW_INVALID_ATTNO,
                )
            }
        {
            n += 1;
        }
    }
    Ok(n)
}

pub(crate) unsafe fn sift_cpg_amcost_range_sel(
    root: *mut c_void,
    path: *mut c_void,
    ris: *const *mut c_void,
    nris: c_int,
    out_sel: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut rp = SiftF1APgReq::sub(1).i(1, 1).p(0, path);
        // SAFETY: reads `IndexPath.indexinfo`.
        unsafe { call1_infallible(1, &mut rp) };
        let mut rii = SiftF1APgReq::sub(1).i(1, 2).p(0, rp.p[1]);
        unsafe { call1_infallible(1, &mut rii) };
        let mut rrel = SiftF1APgReq::sub(1).i(1, 3).p(0, rii.p[1]);
        unsafe { call1_infallible(1, &mut rrel) };
        let mut lst = ptr::null_mut();
        for i in 0..nris as usize {
            // SAFETY: `i < nris`.
            lst = unsafe { bms_op_ptr(4, lst, *ris.add(i), 0)? };
        }
        let mut rs = SiftF1APgReq::sub(0)
            .i(1, 1)
            .p(0, root)
            .p(1, lst)
            .u(0, rrel.u32s[0])
            .b(0, true);
        let sel_res = unsafe { call1(1, &mut rs) };
        unsafe { list_free(lst) };
        sel_res?;
        // SAFETY: `out_sel` is writable.
        unsafe { *out_sel = rs.f64s[0] };
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn sift_cpg_amcost_extract(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    out: *mut CostPlanInC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let env = unsafe { cost_env() };
        let mut rp = SiftF1APgReq::sub(1).i(1, 1).p(0, path);
        unsafe { call1_infallible(1, &mut rp) };
        let mut rii = SiftF1APgReq::sub(1).i(1, 2).p(0, rp.p[1]);
        unsafe { call1_infallible(1, &mut rii) };
        let mut rrel = SiftF1APgReq::sub(1).i(1, 3).p(0, rii.p[1]);
        unsafe { call1_infallible(1, &mut rrel) };

        let indexoid = rii.u32s[0];
        let irel = unsafe { index_open(indexoid, ACCESS_SHARE_LOCK)? };
        let close_on_err = |irel: *mut c_void| {
            let _ = unsafe { index_close(irel, ACCESS_SHARE_LOCK) };
        };

        let mut rcr = SiftF1APgReq::sub(2).p(0, irel);
        let cr_check = (|| -> Result<bool, SiftError> {
            if unsafe { is_scope_journal_rel(irel)? } || unsafe { scope_journal_managed(indexoid)? }
            {
                return Ok(true);
            }
            unsafe { call3(5, &mut rcr)? };
            Ok(rcr.b[4])
        })();
        match cr_check {
            Err(e) => {
                close_on_err(irel);
                return Err(e);
            }
            Ok(true) => {
                unsafe { index_close(irel, ACCESS_SHARE_LOCK)? };
                // SAFETY: `out` is writable.
                unsafe { (*out).skip_stale = true };
                return Ok(());
            }
            Ok(false) => {}
        }

        let mut irel_open = true;
        let inner = (|| -> Result<(), SiftError> {
            let mut rgc = SiftF1APgReq::sub(0)
                .i(1, 0)
                .p(0, root)
                .p(1, path)
                .f64v(0, loop_count);
            unsafe { call1(1, &mut rgc)? };
            let mut num_index_tuples = rgc.f64s[1];
            let mut index_sel = rgc.f64s[2];
            let num_sa_scans = rgc.f64s[3];

            let mut handed = 0.0f64;
            let mut eb = SiftErrBuf::zeroed();
            let st = unsafe { sift_rs_col_handed_sel(root, path, false, &mut handed, &mut eb) };
            check_host_st(st, &eb)?;
            if index_sel > 0.0 {
                num_index_tuples *= handed / index_sel;
            }
            index_sel = handed;

            let scale = env.cpu_operator_cost / 0.0025 / SIFT_COST_COL_US_PER_UNIT;
            // SAFETY: `out` is writable.
            let o = unsafe { &mut *out };
            o.scale = scale;
            o.num_index_tuples = num_index_tuples;
            o.index_selectivity = index_sel;
            o.num_sa_scans = num_sa_scans;
            o.rel_pages = rrel.f64s[0];
            o.rel_tuples = rrel.f64s[1];
            o.index_pages = rii.f64s[0];
            o.seq_page_cost = env.seq_page_cost;
            o.cpu_tuple_cost = env.cpu_tuple_cost;
            o.cpu_index_tuple_cost = env.cpu_index_tuple_cost;
            o.nkeycolumns = rii.i32s[2];
            o.is_index_scan = rp.b[0];
            o.is_index_only = rp.b[1];

            let scandir = rp.i32s[3];
            let pathkeys = rp.p[5];
            if scandir != 0 && !pathkeys.is_null() {
                let mut pair = false;
                let mut te0_expr = ptr::null_mut();
                if !rii.p[2].is_null() {
                    let te0 = unsafe { list_nth_ptr(rii.p[2], 0) };
                    let mut rte = SiftF1APgReq::sub(1).i(1, 5).i(2, 2).p(0, te0);
                    unsafe { call1_infallible(1, &mut rte) };
                    te0_expr = rte.p[1];
                    if !rte.p[2].is_null() {
                        let nm = unsafe { CStr::from_ptr(rte.p[2].cast()) };
                        pair = nm.to_bytes() == b"sift_ordered_pair_scan";
                    }
                }
                let first_ptr = rcr.p[7].cast::<c_int>();
                let leaf = unsafe { *first_ptr.add(1) };
                let pagg = rcr.p[4].cast::<SiftCPaggSpecC>();
                o.is_ordered = true;
                o.ordered_whole = pair
                    || (leaf >= 0
                        && !pagg.is_null()
                        && unsafe { (*pagg).glayout[leaf as usize] == F1_CGORD_OL_WHOLE });
                o.ordered_groups = if pair && !rp.p[2].is_null() {
                    1.0
                } else if pair {
                    let mut rng = SiftF1APgReq::sub(0)
                        .i(1, 1)
                        .p(0, root)
                        .p(1, te0_expr)
                        .f64v(1, rrel.f64s[1].max(1.0));
                    unsafe { call1(1, &mut rng)? };
                    rng.f64s[0].min(num_index_tuples)
                } else {
                    0.0
                };
                unsafe { index_close(irel, ACCESS_SHARE_LOCK)? };
                irel_open = false;
                return Ok(());
            }

            let nk = rii.i32s[2] as usize;
            let first_copy =
                unsafe { palloc_cur((nk + 1) * size_of::<c_int>(), false)? }.cast::<c_int>();
            // SAFETY: `rcr.p[7]` holds `cr->first` with `nk + 1` entries.
            unsafe { ptr::copy_nonoverlapping(rcr.p[7].cast::<c_int>(), first_copy, nk + 1) };
            o.first = first_copy;
            o.nleaves = rcr.i32s[5];
            let (ls0, z0, _, _) = leaf_cache_entry(irel, ptr::null())?;
            o.ls = ls0;
            o.z = z0.cast();
            unsafe { index_close(irel, ACCESS_SHARE_LOCK)? };
            irel_open = false;

            o.ios_var_cols = if o.is_index_only {
                unsafe { ios_var_columns(&rii, &rrel)? }
            } else {
                0
            };

            let mut rroot = SiftF1APgReq::sub(1).i(1, 4).p(0, root);
            unsafe { call1_infallible(1, &mut rroot) };
            let ic_list = rp.p[2];
            let nic = unsafe { list_len(ic_list) };
            if rroot.b[0] {
                for i in 0..nic {
                    let ic = unsafe { list_nth_ptr(ic_list, i) };
                    let mut ric = SiftF1APgReq::sub(1).i(1, 5).i(2, 0).p(0, ic);
                    unsafe { call1_infallible(1, &mut ric) };
                    let nq = unsafe { list_len(ric.p[1]) };
                    for j in 0..nq {
                        let ri = unsafe { list_nth_ptr(ric.p[1], j) };
                        let mut rri = SiftF1APgReq::sub(1).i(1, 5).i(2, 1).p(0, ri);
                        unsafe { call1_infallible(1, &mut rri) };
                        if unsafe { pg_bool_query(6, rri.p[1], root)? } {
                            o.rescan = 0.9
                                * (rrel.f64s[0] * env.seq_page_cost
                                    + rrel.f64s[1] * env.cpu_tuple_cost);
                        }
                    }
                }
            }

            let mut total_q = 0usize;
            for i in 0..nic {
                let ic = unsafe { list_nth_ptr(ic_list, i) };
                let mut ric = SiftF1APgReq::sub(1).i(1, 5).i(2, 0).p(0, ic);
                unsafe { call1_infallible(1, &mut ric) };
                total_q += unsafe { list_len(ric.p[1]).max(0) as usize };
            }
            let qs = if total_q > 0 {
                unsafe { palloc_cur(total_q * size_of::<CostQualC>(), true)? }.cast::<CostQualC>()
            } else {
                ptr::null_mut()
            };
            let opfams = rii.p[3].cast::<u32>();
            let mut qi = 0usize;
            for i in 0..nic {
                let ic = unsafe { list_nth_ptr(ic_list, i) };
                let mut ric = SiftF1APgReq::sub(1).i(1, 5).i(2, 0).p(0, ic);
                unsafe { call1_infallible(1, &mut ric) };
                let col = ric.i32s[3];
                let leaf = unsafe { *first_copy.add((col + 1) as usize) };
                let opf = unsafe { *opfams.add(col as usize) };
                let nq = unsafe { list_len(ric.p[1]) };
                for j in 0..nq {
                    let ri = unsafe { list_nth_ptr(ric.p[1], j) };
                    let mut rri = SiftF1APgReq::sub(1).i(1, 5).i(2, 1).p(0, ri);
                    unsafe { call1_infallible(1, &mut rri) };
                    let cl = rri.p[1];
                    let ci = unsafe { node_inspect(cl) };
                    let tag = ci.i32s[2];
                    let opno = if tag == TAG_OP_EXPR || tag == TAG_SAO_EXPR {
                        ci.u32s[0]
                    } else {
                        0
                    };
                    // SAFETY: `qi < total_q`.
                    let q = unsafe { &mut *qs.add(qi) };
                    qi += 1;
                    q.col = col;
                    q.leaf = leaf;
                    q.ri_ptr = ri;
                    q.is_op = tag == TAG_OP_EXPR;
                    q.is_sao = tag == TAG_SAO_EXPR;
                    q.is_nulltest = tag == TAG_NULL_TEST;
                    q.use_or = q.is_sao && ci.b[0];
                    q.strategy = if opno != 0 {
                        unsafe { pg_oid_query(6, opno, opf, 0, ptr::null_mut())? as c_int }
                    } else {
                        0
                    };
                    q.is_prefix = q.is_op && unsafe { prefix_clause(ci.p[1], q.strategy)? };
                    let mut rcs = SiftF1APgReq::sub(0)
                        .i(1, 1)
                        .p(0, root)
                        .p(1, ri)
                        .u(0, rrel.u32s[0])
                        .b(1, true);
                    unsafe { call1(1, &mut rcs)? };
                    q.sel = rcs.f64s[0];
                    q.arr_len = if q.is_sao {
                        let snd = unsafe { list_nth_ptr(ci.p[1], 1) };
                        let mut ral = SiftF1APgReq::sub(0).i(1, 1).p(0, root).p(1, snd).b(2, true);
                        unsafe { call1(1, &mut ral)? };
                        ral.f64s[0]
                    } else {
                        1.0
                    };
                    if !o.z.is_null() {
                        // SAFETY: `o.z` is a valid `SiftColZonesC`.
                        let zref = unsafe { &*o.z };
                        if leaf >= 0
                            && leaf < zref.ncols
                            && !unsafe { *zref.lo.add(leaf as usize) }.is_null()
                        {
                            let mut set_p = ptr::null();
                            q.has_range = unsafe {
                                clause_range(
                                    root,
                                    opf,
                                    cl,
                                    &mut q.lo,
                                    &mut q.hi,
                                    &mut set_p,
                                    &mut q.nset,
                                )?
                            };
                            q.set = set_p;
                            if !q.has_range
                                && q.is_op
                                && unsafe { list_len(ci.p[1]) } == 2
                                && q.strategy == BT_EQUAL
                            {
                                let a0 = unsafe { node_inspect(list_nth_ptr(ci.p[1], 0)) };
                                let a1 = unsafe { node_inspect(list_nth_ptr(ci.p[1], 1)) };
                                if a0.i32s[2] != TAG_CONST && a1.i32s[2] != TAG_CONST {
                                    q.is_param_eq = true;
                                }
                            }
                        }
                    }
                }
            }
            o.quals = qs;
            o.nquals = qi as c_int;
            Ok(())
        })();
        if let Err(e) = inner {
            if irel_open {
                close_on_err(irel);
            }
            return Err(e);
        }
        Ok(())
    })();
    status_from_res(res, err)
}
