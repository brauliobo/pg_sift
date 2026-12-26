//! Rust leaf wrappers & migrated orchestration for `r3_f2su_ffi::unnest_*` (part A, replacing `f2_agg_pg_unnest.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValue};
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ARRAY_OP, A_DATUM_OP, A_ENV_GLOBALS, A_ERR_OP, A_FUNC_TZ_OP, A_MCXT_QUERY, A_MEM_ALLOC,
    A_NODE_UNPACK, A_REL_META, A_STAT_PHASE, A_STORE_META, A_STR_NODE, A_TYPE_OP, F2AggLeafArgs,
    call_a, call_b, call_c, pg_list_len, pg_list_nth, pg_list_nth_int, pg_mcxt_alloc,
    pg_mcxt_current, pg_mcxt_parent, pg_mcxt_switch, pg_repalloc0,
};
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem,
};
use crate::r3_aex_ffi::unnest_plan_ffi::CSiftUnEmit;
use crate::r3_aex_ffi::unnest_test::CSiftAggStreamIn;
use crate::r3_f2su_ffi::unnest_run::abi::{
    CSiftAggCol, CSiftAggInCol, CSiftColPrune, CSiftParPlan, CSiftStarPush, CSiftUnLayout,
    CUHeapIter, CUNodeInfo, CUnLeaves, CUnRun,
};

use crate::f2::agg::consts::C_COLLATION_OID;

pub(crate) unsafe fn u_pg_node_unpack(n: *const c_void, strip_relabel: bool, o: *mut CUNodeInfo) {
    unsafe { ptr::write_bytes(o, 0, 1) };
    let a = unsafe {
        F2AggLeafArgs::default()
            .ps([n.cast_mut()])
            .bs_arr([strip_relabel])
            .qa(A_NODE_UNPACK)
    };
    let ov = unsafe { &mut *o };
    ov.kind = a.s[0];
    let (o1, o2, i1, i2, b1, p1, p2) = match a.s[0] {
        1 => (
            a.w[0],
            0,
            a.s[1],
            a.s[2],
            a.s[3] == 0,
            ptr::null_mut(),
            ptr::null_mut(),
        ),
        2 => {
            ov.oid = a.w[0];
            ov.b1 = a.b[0];
            ov.val = a.u[0] as usize;
            return;
        }
        3 => (
            a.w[0],
            a.w[1],
            a.s[1],
            a.w[2] as c_int,
            false,
            a.p[1],
            a.p[3],
        ),
        4 => (a.w[0], 0, a.s[1], 0, false, a.p[1], ptr::null_mut()),
        5 => (0, 0, a.s[1], 0, a.b[0], a.p[1], ptr::null_mut()),
        6 => (0, 0, a.s[1], a.s[2], false, a.p[1], ptr::null_mut()),
        7 => (a.w[0], a.w[2], a.s[1], 0, a.b[0], a.p[1], ptr::null_mut()),
        8 => (0, 0, a.s[1], 0, false, a.p[1], a.p[2]),
        9 => (
            a.w[0],
            0,
            a.s[1],
            a.s[2],
            false,
            ptr::null_mut(),
            ptr::null_mut(),
        ),
        _ => return,
    };
    ov.oid = o1;
    ov.oid2 = o2;
    ov.i1 = i1;
    ov.i2 = i2;
    ov.b1 = b1;
    ov.p1 = p1;
    ov.p2 = p2;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_const_extract(
    c: *const c_void,
    kind: c_int,
    sp: *mut *const c_char,
    slen: *mut u32,
    im: *mut i32,
    id: *mut i32,
    it: *mut i64,
    fin: *mut bool,
) {
    let nu = unsafe {
        F2AggLeafArgs::default()
            .ps([c.cast_mut()])
            .qa(A_NODE_UNPACK)
    };
    let mut a = F2AggLeafArgs::default().us_arr([nu.u[0]]);
    if kind == 0 {
        a.w[0] = 4;
        unsafe { call_a(A_DATUM_OP, &mut a, ptr::null_mut()) };
        unsafe {
            *sp = a.p[0].cast();
            *slen = a.w[0];
        }
    } else {
        a.w[0] = 5;
        unsafe { call_a(A_DATUM_OP, &mut a, ptr::null_mut()) };
        unsafe {
            *fin = a.b[0];
            *im = a.s[0];
            *id = a.s[1];
            *it = a.i[0];
        }
    }
}

pub(crate) unsafe fn u_pg_alloc(
    cx: *mut c_void,
    old_p: *mut c_void,
    old_sz: usize,
    sz: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if !old_p.is_null() {
        return unsafe { pg_repalloc0(old_p, old_sz, sz, err) };
    }
    unsafe { pg_mcxt_alloc(cx.cast(), sz, align, zero, err) }
}

pub(crate) unsafe fn u_pg_mcxt_ctx(cx: *mut c_void, op: c_int) -> *mut c_void {
    match op {
        0 => unsafe { pg_mcxt_parent(cx.cast()) }.cast(),
        1 => unsafe { pg_mcxt_current() }.cast(),
        _ => unsafe { pg_mcxt_switch(cx.cast()) }.cast(),
    }
}

pub(crate) unsafe fn u_pg_globals(wm_kb: *mut u64, hm_bytes: *mut u64, exact_f: *mut bool) {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    unsafe {
        *wm_kb = a.s[0] as u64;
        *hm_bytes = a.u[2];
        *exact_f = a.b[5];
    }
}

pub(crate) unsafe fn u_pg_list_nth_int(l: *const c_void, idx: c_int) -> c_int {
    unsafe { pg_list_nth_int(l, idx) }
}

pub(crate) unsafe fn u_pg_type_meta(
    typid: u32,
    len: *mut i16,
    byval: *mut bool,
    align: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default().ws_arr([4, typid]);
    let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *len = a.s[0] as i16;
            *byval = a.b[0];
            *align = a.s[1] as c_char;
        }
    }
    st
}

pub(crate) unsafe fn u_pg_datum_copy(
    cx: *mut c_void,
    d: usize,
    byval: bool,
    typlen: i16,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = if !cx.is_null() {
        unsafe { pg_mcxt_switch(cx.cast()) }
    } else {
        ptr::null_mut()
    };
    let mut a = F2AggLeafArgs::default()
        .us_arr([d as u64])
        .bs_arr([byval])
        .ss_arr([i32::from(typlen)]);
    let st = unsafe { call_a(A_DATUM_OP, &mut a, err) };
    if !cx.is_null() {
        unsafe { pg_mcxt_switch(old) };
    }
    if st == SiftStatus::Ok {
        unsafe { *out = a.u[0] as usize };
    }
    st
}

pub(crate) unsafe fn u_pg_heap_attno(host: *mut c_void, table: bool, att: c_int) -> i16 {
    if table {
        return att as i16;
    }
    let a = unsafe { F2AggLeafArgs::ws(3, att).ps([host]).qa(A_REL_META) };
    a.s[1] as i16
}

pub(crate) unsafe fn u_pg_spec_vatt_col(
    spec: *const CSiftAggSpec,
    attno: c_int,
    typid: u32,
    scale: c_int,
) -> CSiftAggCol {
    let mut out: CSiftAggCol = unsafe { core::mem::zeroed() };
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ss_arr([26, attno, scale])
            .ws_arr([0, typid])
            .ps([spec.cast_mut().cast(), (&raw mut out).cast()])
            .qc(203)
    };
    out
}

pub(crate) unsafe fn u_pg_pdel_lookup(
    lk: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    arg: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 25).ps([lk as usize as *mut c_void, arg]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_phase_visit(which: c_int) {
    if (0..5).contains(&which) {
        let _a = unsafe { F2AggLeafArgs::ws(0, 60 + which).qa(A_STAT_PHASE) };
    }
}

pub(crate) unsafe fn u_pg_float_overflow(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(1, 0);
    unsafe { call_a(A_ERR_OP, &mut a, err) }
}

pub(crate) unsafe fn u_pg_host_leaves(
    host: *mut c_void,
    table: bool,
    out: *mut CUnLeaves,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default().ps([host]).bs_arr([table, !table]);
    let st = unsafe { call_a(A_STORE_META, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out = CUnLeaves {
                schema: a.p[1].cast(),
                first: a.p[2].cast(),
                key_leaf: a.p[4].cast(),
            };
        }
    }
    st
}

pub(crate) unsafe fn u_pg_map_begin(
    u: *mut CUnRun,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2e_f2agg_ffi::map_cover_ffi::lifecycle::sift_rs_map_preagg_begin(
            u.cast(),
            out.cast(),
            err,
        )
    }
}

pub(crate) unsafe fn u_pg_map_end(map: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::f2e_f2agg_ffi::map_cover_ffi::lifecycle::sift_rs_map_preagg_end(map.cast(), err)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_star_scan_keys(
    star: *mut c_void,
    index: *mut c_void,
    base: *mut c_void,
    nbase: c_int,
    max_vals: c_int,
    out: *mut *mut c_void,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([0, nbase, max_vals])
        .ps([star, index, base]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out = a.p[0];
            *n_out = a.s[3];
        }
    }
    st
}

pub(crate) unsafe fn u_pg_star_attach(
    star: *mut c_void,
    pipe: *mut CSiftAggPipe,
    open_raw: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, if open_raw { 29 } else { 31 }).ps([star, pipe.cast()]);
    unsafe { call_c(202, &mut a, err) }
}

pub(crate) unsafe fn u_pg_pipe_sink(
    p: *mut CSiftAggPipe,
    bs: *const CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 1).ps([p.cast(), bs.cast_mut().cast()]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_vet_begin(
    v: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 2).ps([v, heap, snap, stats.cast()]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_bq_open(
    u: *mut CUnRun,
    cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggInCol) -> *const CSiftVec,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &mut *u };
    let mut inp = [0u64; 1400];
    let mut ii = F2AggLeafArgs::ws(0, 1)
        .bs_arr([!ur.table])
        .ps([inp.as_mut_ptr().cast(), ur.host]);
    let st = unsafe { call_c(202, &mut ii, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut a = F2AggLeafArgs::ws(0, 3).ps([
        u.cast(),
        inp.as_mut_ptr().cast(),
        cb as usize as *mut c_void,
        arg,
    ]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        ur.bq = a.p[0];
    }
    st
}

pub(crate) unsafe fn u_pg_bq_filter(
    bq: *mut c_void,
    bs: *mut CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 4).ps([bq, bs.cast()]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_elem_eval_open(
    ew: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(1, 2).ps([ew]);
    let st = unsafe { call_b(104, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_elem_eval(
    eev: *mut c_void,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    in_p: *const crate::agg2_planner_ffi::unnest_core::CSiftUnnestIn,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 5).ws_arr([0, lo, hi]).ps([
        eev,
        ev.cast_mut().cast(),
        in_p.cast_mut().cast(),
        keep.cast(),
    ]);
    unsafe { call_c(203, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_elem_col_vec(
    el: *const CSiftAggXElem,
    c: c_int,
    et: u32,
    data: *const c_void,
    valid: *const u64,
    n: u32,
    cx: *mut c_void,
    out: *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([6, c])
        .ws_arr([0, et, n])
        .ps([
            el.cast_mut().cast(),
            data.cast_mut(),
            valid.cast_mut().cast(),
            cx,
            out.cast(),
        ]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_clause_bind<C>(
    exprs: *const c_void,
    spec: *const CSiftAggSpec,
    out: *mut C,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(1, 0).ps([exprs.cast_mut(), spec.cast_mut().cast(), out.cast()]);
    let st = unsafe { call_b(104, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok = a.b[0] };
    }
    st
}

pub(crate) unsafe fn u_pg_zone_tests(
    spec: *const CSiftAggSpec,
    host: *mut c_void,
    star: *mut c_void,
    nz: *mut c_int,
    stats: *mut CSiftAggScanStats,
    out: *mut *const CSiftColPrune,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 7).ps([spec.cast_mut().cast(), host, star, stats.cast()]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *nz = a.s[1];
            *out = a.p[0].cast();
        }
    }
    st
}

pub(crate) unsafe fn u_pg_un_setup(
    em: *mut CSiftUnEmit,
    lay: *const CSiftUnLayout,
    g: *mut c_void,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, 8).ps([em.cast(), lay.cast_mut().cast(), g, star]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_un_emit_op(
    em: *mut CSiftUnEmit,
    op: c_int,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
    k: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    if op == 0 {
        a.s[0] = 9;
        a.w[1] = m;
        a.p[0] = em.cast();
        a.p[1] = fact.cast_mut().cast();
        a.p[2] = elems.cast_mut().cast();
        return unsafe { call_c(203, &mut a, err) };
    }
    a.w[0] = 2;
    a.s[0] = if op == 1 {
        1
    } else if op == 3 {
        2
    } else {
        0
    };
    a.s[1] = k;
    a.w[1] = m;
    a.p[0] = em.cast();
    unsafe { call_b(104, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_pair_buf_op(
    buf: *mut c_void,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    k: u32,
    late: *const *mut c_void,
    op: c_int,
    cnt_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    a.s[0] = match op {
        0 => 10,
        1 => 11,
        _ => 12,
    };
    a.p[0] = buf;
    a.p[1] = em.cast_mut().cast();
    a.p[2] = fact.cast_mut().cast();
    a.p[3] = ev.cast_mut().cast();
    if op == 1 {
        a.w[1] = row;
        a.w[2] = k;
    } else if op != 0 {
        a.p[4] = keep.cast_mut().cast();
        a.p[5] = late.cast_mut().cast();
        a.w[1] = nel;
        a.w[2] = row;
    }
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok && op != 0 && op != 1 && !cnt_out.is_null() {
        unsafe { *cnt_out = a.w[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_un_month_col(
    em: *mut CSiftUnEmit,
    i: c_int,
    src: *const CSiftVec,
    n: u16,
    mask: *const u64,
    cx: *mut c_void,
    out: *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([13, i])
        .ws_arr([0, u32::from(n)])
        .ps([
            em.cast(),
            src.cast_mut().cast(),
            mask.cast_mut().cast(),
            cx,
            out.cast(),
        ]);
    unsafe { call_c(203, &mut a, err) }
}

pub(crate) unsafe fn u_pg_un_pairs_new(
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([14, ncols, nel])
        .ws_arr([0, eused])
        .ps([pipe.cast()]);
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[0] };
    }
    st
}
