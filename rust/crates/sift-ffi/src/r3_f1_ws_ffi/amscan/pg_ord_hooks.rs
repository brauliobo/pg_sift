//! Ordered/address path generation, rel-info planner hooks, and public C planner
//! entrypoints for Format 1 AM scan (`src/host_pg/f1_leaf_a1.c` op 1 + `f1_leaf_a3.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::keycols::sift_col_list_has;
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, index_close, index_open, list_len, list_nth_ptr, opt_str,
    pstrdup,
};
use crate::r3_f1_bm_ffi::root::rel_cache::leaf_cache_entry;
use crate::r3_f1_ws_ffi::amscan::cost_ranges::sift_rs_col_amcostestimate;
use crate::r3_f1_ws_ffi::amscan::ordered::sift_col_ordered_type;
use crate::r3_f1_ws_ffi::amscan::pg_cost_paths::{
    CostEnv, bms_next, bms_op_bool, bms_op_ptr, cost_env, is_scope_journal_rel, node_inspect,
    pg_bool_query, pg_oid_query, pull_varattnos, scope_journal_managed,
};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

use crate::abi::consts::{RELOPT_BASEREL, SIFT_FORMAT_MAJOR};
use crate::f2_source::consts::SIFT_FORMAT2_MAJOR;
use crate::r3_f1_bm_ffi::f1_engine::{BT_EQUAL, BT_GREATER, BT_LESS};
use crate::r3_f1_bm_ffi::pg_req_a::{
    F1A_ANYELEMENTOID as ANYELEMENTOID, F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO,
    F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_INDEX_PATH as TAG_INDEX_PATH, F1A_TAG_LIST as TAG_LIST, F1A_TAG_OP_EXPR as TAG_OP_EXPR,
    F1A_TAG_RELABEL as TAG_RELABEL, F1A_TAG_SAO_EXPR as TAG_SAO_EXPR, F1A_TAG_VAR as TAG_VAR,
};

unsafe fn column_not_null(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let mut r = SiftF1APgReq::sub(i32::from(attno)).u(0, relid).b(3, true);
    // SAFETY: probes PG `ATTNUM` syscache via `f1_leaf_a3.c` op 3.
    unsafe { call3(3, &mut r)? };
    Ok(r.b[1] && r.b[2])
}

unsafe fn ordered_pair_mode(indexoid: u32, tuples: f64) -> Result<bool, SiftError> {
    let irel = unsafe { index_open(indexoid, ACCESS_SHARE_LOCK)? };
    let res = (|| -> Result<bool, SiftError> {
        let (ls, _, _, _) = leaf_cache_entry(irel, ptr::null())?;
        let mut rcr = SiftF1APgReq::sub(2).p(0, irel);
        unsafe { call3(5, &mut rcr)? };
        let first = rcr.p[7].cast::<c_int>();
        let f1 = unsafe { *first.add(1) };
        let f2 = unsafe { *first.add(2) };
        let ok = if !ls.is_null() && f1 >= 0 && f2 >= 0 {
            // SAFETY: `f2` is a valid leaf index in `ls`.
            let s2 = unsafe { &*ls.add(f2 as usize) };
            s2.gord_gcol == f1
                && s2.gord_grp_rows >= tuples.max(1.0) * 0.95
                && s2.gord_compact_blocks <= 0.0
        } else {
            false
        };
        Ok(ok)
    })();
    let _ = unsafe { index_close(irel, NO_LOCK) };
    res
}

unsafe fn group_equality(
    rel_r: &SiftF1APgReq,
    gvar: *mut c_void,
    gvtype: u32,
    gfam: u32,
) -> Result<*mut c_void, SiftError> {
    let eq_op = unsafe { pg_oid_query(5, gfam, gvtype, BT_EQUAL, ptr::null_mut())? };
    let nri = unsafe { list_len(rel_r.p[2]) };
    for i in 0..nri {
        let ri = unsafe { list_nth_ptr(rel_r.p[2], i) };
        let mut rri = SiftF1APgReq::sub(1).i(1, 5).i(2, 1).p(0, ri);
        unsafe { call1_infallible(1, &mut rri) };
        let ci = unsafe { node_inspect(rri.p[1]) };
        if ci.i32s[2] != TAG_OP_EXPR
            || rri.b[0]
            || !unsafe { bms_op_bool(7, rri.p[2], rel_r.p[5], 0) }
        {
            continue;
        }
        if unsafe { list_len(ci.p[1]) } != 2 || ci.u32s[0] != eq_op {
            continue;
        }
        let a0 = unsafe { list_nth_ptr(ci.p[1], 0) };
        let a1 = unsafe { list_nth_ptr(ci.p[1], 1) };
        if !unsafe { pg_bool_query(5, a0, gvar)? } {
            continue;
        }
        if unsafe { pg_oid_query(1, 0, 0, 0, a1)? } == gvtype
            && !unsafe { pg_bool_query(4, a1, ptr::null_mut())? }
            && !unsafe { pg_bool_query(2, a1, ptr::null_mut())? }
        {
            return Ok(ri);
        }
    }
    Ok(ptr::null_mut())
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_pair_paths(
    root: *mut c_void,
    rel: *mut c_void,
    rel_r: &SiftF1APgReq,
    ii: *mut c_void,
    ii_r: &SiftF1APgReq,
    gvar: *mut c_void,
    gvtype: u32,
    used_in: *mut c_void,
    added: &mut *mut c_void,
) -> Result<(), SiftError> {
    if ii_r.i32s[2] < 2 {
        return Ok(());
    }
    let keys = ii_r.p[4].cast::<i16>();
    let canret = ii_r.p[6].cast::<bool>();
    // SAFETY: `nkeycolumns >= 2`.
    let (k0, k1, cr1) = unsafe { (*keys, *keys.add(1), *canret.add(1)) };
    if k1 <= 0 || !cr1 || k1 == k0 {
        return Ok(());
    }
    let te1 = unsafe { list_nth_ptr(ii_r.p[2], 1) };
    let mut rte1 = SiftF1APgReq::sub(1).i(1, 5).i(2, 2).p(0, te1);
    unsafe { call1_infallible(1, &mut rte1) };
    let kvar = rte1.p[1];
    let kvi = unsafe { node_inspect(kvar) };
    if kvi.i32s[2] != TAG_VAR || !unsafe { sift_col_ordered_type(kvi.u32s[0]) } {
        return Ok(());
    }
    let kvtype = kvi.u32s[0];
    let mut used = unsafe { bms_op_ptr(0, used_in, ptr::null_mut(), 0)? };
    used = unsafe {
        bms_op_ptr(
            1,
            used,
            ptr::null_mut(),
            i32::from(k0) - FIRST_LOW_INVALID_ATTNO,
        )?
    };
    used = unsafe {
        bms_op_ptr(
            1,
            used,
            ptr::null_mut(),
            i32::from(k1) - FIRST_LOW_INVALID_ATTNO,
        )?
    };
    if !unsafe { bms_op_bool(6, used, ptr::null_mut(), 0) } {
        return Ok(());
    }
    let gcls = unsafe { pg_oid_query(3, gvtype, 0, 0, ptr::null_mut())? };
    let kcls = unsafe { pg_oid_query(3, kvtype, 0, 0, ptr::null_mut())? };
    if gcls == 0 || kcls == 0 {
        return Ok(());
    }
    let gfam = unsafe { pg_oid_query(4, gcls, 0, 0, ptr::null_mut())? };
    let kfam = unsafe { pg_oid_query(4, kcls, 0, 0, ptr::null_mut())? };
    let eq = unsafe { group_equality(rel_r, gvar, gvtype, gfam)? };
    let clauses = if !eq.is_null() {
        let mut ric = SiftF1APgReq::sub(3).i(1, 3).p(0, eq);
        unsafe { call1(1, &mut ric)? };
        ric.p[1]
    } else {
        ptr::null_mut()
    };
    let mut oi: *mut c_void = ptr::null_mut();
    for d in 0..2 {
        let dir = if d == 0 { 1 } else { -1 };
        let strat = if d == 0 { BT_LESS } else { BT_GREATER };
        let gop = unsafe { pg_oid_query(5, gfam, gvtype, strat, ptr::null_mut())? };
        let kop = unsafe { pg_oid_query(5, kfam, kvtype, strat, ptr::null_mut())? };
        if gop == 0 || kop == 0 {
            continue;
        }
        let mut pk = if !eq.is_null() {
            let mut rpk = SiftF1APgReq::sub(3)
                .i(1, 4)
                .p(0, root)
                .p(1, kvar)
                .p(2, rel_r.p[5])
                .u(0, kop)
                .b(0, true);
            unsafe { call1(1, &mut rpk)? };
            rpk.p[4]
        } else {
            let mut rpk = SiftF1APgReq::sub(3)
                .i(1, 4)
                .p(0, root)
                .p(1, gvar)
                .p(2, rel_r.p[5])
                .u(0, gop)
                .b(0, true);
            unsafe { call1(1, &mut rpk)? };
            let mut p1 = rpk.p[4];
            if !p1.is_null() {
                let mut rpk2 = SiftF1APgReq::sub(3)
                    .i(1, 4)
                    .p(0, root)
                    .p(1, kvar)
                    .p(2, rel_r.p[5])
                    .u(0, kop)
                    .b(0, true);
                unsafe { call1(1, &mut rpk2)? };
                p1 = unsafe { bms_op_ptr(9, p1, rpk2.p[4], 0)? };
            }
            p1
        };
        let mut rtr = SiftF1APgReq::sub(3)
            .i(1, 4)
            .p(0, root)
            .p(1, rel)
            .p(2, pk)
            .b(1, true);
        unsafe { call1(1, &mut rtr)? };
        pk = rtr.p[4];
        if pk.is_null() {
            continue;
        }
        if oi.is_null() {
            let mut rrte = SiftF1APgReq::sub(1)
                .i(1, 5)
                .i(2, 3)
                .p(0, root)
                .u(0, rel_r.u32s[0]);
            unsafe { call1_infallible(1, &mut rrte) };
            if !unsafe { column_not_null(rrte.u32s[1], k0)? }
                || !unsafe { ordered_pair_mode(ii_r.u32s[0], rel_r.f64s[1])? }
            {
                return Ok(());
            }
            let mut rcl = SiftF1APgReq::sub(3)
                .i(1, 2)
                .p(0, ii)
                .p(1, c"sift_ordered_pair_scan".as_ptr().cast_mut().cast());
            unsafe { call1(1, &mut rcl)? };
            oi = rcl.p[2];
        }
        let mut rcp = SiftF1APgReq::sub(3)
            .i(1, 4)
            .p(0, root)
            .p(1, oi)
            .p(2, clauses)
            .p(5, pk)
            .i(2, dir)
            .f64v(0, 1.0)
            .b(2, true)
            .b(3, true);
        unsafe { call1(1, &mut rcp)? };
        *added = unsafe { bms_op_ptr(4, *added, rcp.p[4], 0)? };
    }
    Ok(())
}

pub(crate) unsafe fn r3_d_add_ordered_paths_pg_try(
    root: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let env = unsafe { cost_env() };
        let mut rrel = SiftF1APgReq::sub(1).i(1, 3).p(0, rel);
        unsafe { call1_infallible(1, &mut rrel) };
        let mut rrte = SiftF1APgReq::sub(1)
            .i(1, 5)
            .i(2, 3)
            .p(0, root)
            .u(0, rrel.u32s[0]);
        unsafe { call1_infallible(1, &mut rrte) };
        if rrte.b[0] || !unsafe { pg_bool_query(0, root, rel)? } {
            return Ok(());
        }
        let mut added = ptr::null_mut();
        let nidx = unsafe { list_len(rrel.p[3]) };
        for i in 0..nidx {
            let ii = unsafe { list_nth_ptr(rrel.p[3], i) };
            let mut rii = SiftF1APgReq::sub(1).i(1, 2).p(0, ii);
            unsafe { call1_infallible(1, &mut rii) };
            let keys = rii.p[4].cast::<i16>();
            let canret = rii.p[6].cast::<bool>();
            let k0 = unsafe { *keys };
            if rii.u32s[1] != env.col_am_oid
                || rii.b[0]
                || rii.b[1]
                || k0 <= 0
                || !unsafe { *canret }
                || unsafe { pg_oid_query(0, rii.u32s[0], 0, 0, ptr::null_mut())? }
                    != u32::from(SIFT_FORMAT_MAJOR)
                || unsafe { scope_journal_managed(rii.u32s[0])? }
            {
                continue;
            }
            let te0 = unsafe { list_nth_ptr(rii.p[2], 0) };
            let mut rte0 = SiftF1APgReq::sub(1).i(1, 5).i(2, 2).p(0, te0);
            unsafe { call1_infallible(1, &mut rte0) };
            let var = rte0.p[1];
            let vi = unsafe { node_inspect(var) };
            if vi.i32s[2] != TAG_VAR || !unsafe { sift_col_ordered_type(vi.u32s[0]) } {
                continue;
            }
            let vtype = vi.u32s[0];
            let mut used = unsafe { pull_varattnos(ptr::null_mut(), rrel.p[1], rrel.u32s[0])? };
            let nri = unsafe { list_len(rrel.p[2]) };
            for j in 0..nri {
                let ri = unsafe { list_nth_ptr(rrel.p[2], j) };
                let mut rri = SiftF1APgReq::sub(1).i(1, 5).i(2, 1).p(0, ri);
                unsafe { call1_infallible(1, &mut rri) };
                used = unsafe { pull_varattnos(used, rri.p[1], rrel.u32s[0])? };
            }
            let rem = unsafe {
                let cp = bms_op_ptr(0, used, ptr::null_mut(), 0)?;
                bms_op_ptr(
                    1,
                    cp,
                    ptr::null_mut(),
                    i32::from(k0) - FIRST_LOW_INVALID_ATTNO,
                )?
            };
            if !unsafe { bms_op_bool(6, rem, ptr::null_mut(), 0) } {
                unsafe {
                    add_pair_paths(root, rel, &rrel, ii, &rii, var, vtype, used, &mut added)?
                };
                continue;
            }
            let opclass = unsafe { pg_oid_query(3, vtype, 0, 0, ptr::null_mut())? };
            if opclass == 0 {
                continue;
            }
            let opfamily = unsafe { pg_oid_query(4, opclass, 0, 0, ptr::null_mut())? };
            let mut rcl = SiftF1APgReq::sub(3)
                .i(1, 2)
                .p(0, ii)
                .p(1, c"sift_ordered_scan".as_ptr().cast_mut().cast());
            unsafe { call1(1, &mut rcl)? };
            let oi = rcl.p[2];
            for d in 0..2 {
                let dir = if d == 0 { 1 } else { -1 };
                let strat = if d == 0 { BT_LESS } else { BT_GREATER };
                let opno = unsafe { pg_oid_query(5, opfamily, vtype, strat, ptr::null_mut())? };
                if opno == 0 {
                    continue;
                }
                let mut rpk = SiftF1APgReq::sub(3)
                    .i(1, 4)
                    .p(0, root)
                    .p(1, var)
                    .p(2, rrel.p[5])
                    .u(0, opno)
                    .b(0, true);
                unsafe { call1(1, &mut rpk)? };
                let mut rtr = SiftF1APgReq::sub(3)
                    .i(1, 4)
                    .p(0, root)
                    .p(1, rel)
                    .p(2, rpk.p[4])
                    .b(1, true);
                unsafe { call1(1, &mut rtr)? };
                if !rtr.p[4].is_null() {
                    let mut rcp = SiftF1APgReq::sub(3)
                        .i(1, 4)
                        .p(0, root)
                        .p(1, oi)
                        .p(5, rtr.p[4])
                        .i(2, dir)
                        .f64v(0, 1.0)
                        .b(2, true)
                        .b(3, true);
                    unsafe { call1(1, &mut rcp)? };
                    added = unsafe { bms_op_ptr(4, added, rcp.p[4], 0)? };
                }
            }
        }
        let nadd = unsafe { list_len(added) };
        for i in 0..nadd {
            let p = unsafe { list_nth_ptr(added, i) };
            let mut rap = SiftF1APgReq::sub(3).i(1, 5).p(0, rel).p(1, p);
            unsafe { call1(1, &mut rap)? };
        }
        Ok(())
    })();
    status_from_res(res, err)
}

unsafe fn probe_loops(root_r: &SiftF1APgReq, outer: *mut c_void) -> f64 {
    let mut loops = 0.0f64;
    let sra = root_r.p[2].cast::<*mut c_void>();
    let mut x = -1;
    loop {
        x = unsafe { bms_next(outer, x) };
        if x < 0 {
            break;
        }
        // SAFETY: `x` is a valid index in `root->simple_rel_array`.
        let o = unsafe { *sra.add(x as usize) };
        if !o.is_null() {
            let mut ro = SiftF1APgReq::sub(1).i(1, 3).p(0, o);
            unsafe { call1_infallible(1, &mut ro) };
            if ro.i32s[2] == RELOPT_BASEREL as i32 {
                loops = if loops == 0.0 {
                    ro.f64s[2]
                } else {
                    loops.min(ro.f64s[2])
                };
            }
        }
    }
    loops.max(1.0)
}

unsafe fn add_address_paths(root: *mut c_void, rel: *mut c_void) -> Result<(), SiftError> {
    let env = unsafe { cost_env() };
    let mut rroot = SiftF1APgReq::sub(1).i(1, 4).p(0, root);
    unsafe { call1_infallible(1, &mut rroot) };
    let mut rrel = SiftF1APgReq::sub(1).i(1, 3).p(0, rel);
    unsafe { call1_infallible(1, &mut rrel) };
    let mut added = ptr::null_mut();
    let np = unsafe { list_len(rrel.p[4]) };
    for i in 0..np {
        let p = unsafe { list_nth_ptr(rrel.p[4], i) };
        let ni = unsafe { node_inspect(p) };
        if ni.i32s[2] != TAG_INDEX_PATH {
            continue;
        }
        let mut rip = SiftF1APgReq::sub(1).i(1, 1).p(0, p);
        unsafe { call1_infallible(1, &mut rip) };
        if !rip.b[1] || rip.p[2].is_null() || !rip.p[3].is_null() {
            continue;
        }
        let mut rii = SiftF1APgReq::sub(1).i(1, 2).p(0, rip.p[1]);
        unsafe { call1_infallible(1, &mut rii) };
        if rii.u32s[1] != env.col_am_oid {
            continue;
        }
        let loops = unsafe { probe_loops(&rroot, rip.p[6]) };
        let mut rbp = SiftF1APgReq::sub(3)
            .i(1, 4)
            .p(0, root)
            .p(1, rip.p[1])
            .p(2, rip.p[2])
            .p(3, rip.p[3])
            .p(4, rip.p[4])
            .p(5, rip.p[5])
            .p(6, rip.p[6])
            .i(2, rip.i32s[3])
            .f64v(0, loops)
            .b(2, true)
            .b(3, false);
        unsafe { call1(1, &mut rbp)? };
        let bp = rbp.p[4];
        let mut rbp_i = SiftF1APgReq::sub(1).i(1, 1).p(0, bp);
        unsafe { call1_infallible(1, &mut rbp_i) };
        if rbp_i.f64s[0] >= rip.f64s[0] {
            continue;
        }
        added = unsafe { bms_op_ptr(4, added, bp, 0)? };
        let req_outer = unsafe { bms_op_ptr(3, rrel.p[6], rbp_i.p[6], 0)? };
        let mut rbh = SiftF1APgReq::sub(3)
            .i(1, 4)
            .p(0, root)
            .p(1, rel)
            .p(2, bp)
            .p(3, req_outer);
        unsafe { call1(1, &mut rbh)? };
        added = unsafe { bms_op_ptr(4, added, rbh.p[4], 0)? };
    }
    let nadd = unsafe { list_len(added) };
    for i in 0..nadd {
        let p = unsafe { list_nth_ptr(added, i) };
        let mut rap = SiftF1APgReq::sub(3).i(1, 5).p(0, rel).p(1, p);
        unsafe { call1(1, &mut rap)? };
    }
    Ok(())
}

unsafe fn index_holds_columns_read(
    root_r: &SiftF1APgReq,
    ii_r: &SiftF1APgReq,
    relid: u32,
) -> Result<bool, SiftError> {
    let mut used = unsafe { pull_varattnos(ptr::null_mut(), root_r.p[3], relid)? };
    used = unsafe { pull_varattnos(used, root_r.p[4], relid)? };
    used = unsafe { pull_varattnos(used, root_r.p[5], relid)? };
    let ncols = ii_r.i32s[3] as usize;
    let keys = ii_r.p[4].cast::<i16>();
    let mut x = -1;
    loop {
        x = unsafe { bms_next(used, x) };
        if x < 0 {
            break;
        }
        let attno = (x + FIRST_LOW_INVALID_ATTNO) as i16;
        let mut held = false;
        for i in 0..ncols {
            if unsafe { *keys.add(i) } == attno {
                held = true;
                break;
            }
        }
        if !held {
            return Ok(false);
        }
    }
    Ok(true)
}

unsafe fn point_lookup_qual(
    qual: *mut c_void,
    ii_r: &SiftF1APgReq,
    rel_r: &SiftF1APgReq,
    heapid: u32,
    tid_cols: *const c_char,
    ord_cols: *const c_char,
) -> Result<bool, SiftError> {
    let qi = unsafe { node_inspect(qual) };
    let tag = qi.i32s[2];
    let (opno, args) = if tag == TAG_OP_EXPR && unsafe { list_len(qi.p[1]) } == 2 {
        (qi.u32s[0], qi.p[1])
    } else if tag == TAG_SAO_EXPR && qi.b[0] {
        (qi.u32s[0], qi.p[1])
    } else {
        return Ok(false);
    };
    let mut rnm = SiftF1APgReq::sub(0).i(1, 4).u(0, opno).b(0, false);
    unsafe { call1(1, &mut rnm)? };
    if rnm.p[2].is_null() || unsafe { CStr::from_ptr(rnm.p[2].cast()) }.to_bytes() != b"=" {
        return Ok(false);
    }
    let mut l = unsafe { list_nth_ptr(args, 0) };
    let mut r = unsafe { list_nth_ptr(args, 1) };
    if tag == TAG_OP_EXPR
        && unsafe { node_inspect(r).i32s[2] } == TAG_VAR
        && unsafe { node_inspect(l).i32s[2] } == TAG_CONST
    {
        core::mem::swap(&mut l, &mut r);
    }
    loop {
        let li = unsafe { node_inspect(l) };
        if li.i32s[2] == TAG_RELABEL {
            l = li.p[1];
        } else {
            break;
        }
    }
    let li = unsafe { node_inspect(l) };
    let ri = unsafe { node_inspect(r) };
    if li.i32s[2] != TAG_VAR || ri.i32s[2] != TAG_CONST {
        return Ok(false);
    }
    let (varno, varattno, varlevelsup) = (li.i32s[3] as u32, li.i32s[4] as i16, li.i32s[5]);
    if varno != rel_r.u32s[0] || varlevelsup != 0 || ri.b[0] {
        return Ok(false);
    }
    let mut keys = 1.0f64;
    if tag == TAG_SAO_EXPR {
        let mut ra = SiftF1APgReq::sub(2).i(1, 0).u64v(0, ri.u64s[0]).b(0, false);
        unsafe { call1(1, &mut ra)? };
        keys = f64::from(ra.i32s[2]);
        if keys > 512.0 {
            return Ok(false);
        }
    }
    let mut ran = SiftF1APgReq::sub(1)
        .u(0, heapid)
        .i(2, i32::from(varattno))
        .b(0, true);
    unsafe { call3(2, &mut ran)? };
    let colname = ran.p[1].cast::<c_char>();
    if colname.is_null() {
        return Ok(false);
    }
    let nk = ii_r.i32s[2] as usize;
    let ikeys = ii_r.p[4].cast::<i16>();
    for i in 0..nk {
        if unsafe { *ikeys.add(i) } == varattno {
            if !unsafe { sift_col_list_has(tid_cols, colname) }
                && !unsafe { sift_col_list_has(ord_cols, colname) }
            {
                return Ok(false);
            }
            let mut rst = SiftF1APgReq::sub(i32::from(varattno)).u(0, heapid);
            unsafe { call3(3, &mut rst)? };
            if !rst.b[1] {
                return Ok(false);
            }
            let distinct = rst.f64s[0];
            let per_key = if distinct < 0.0 {
                1.0 / -distinct
            } else {
                rel_r.f64s[1] / distinct.max(1.0)
            };
            return Ok(per_key <= 16.0 && keys * per_key <= 1024.0);
        }
    }
    Ok(false)
}

unsafe fn point_lookup_only(
    root: *mut c_void,
    root_r: &SiftF1APgReq,
    ii_r: &SiftF1APgReq,
    rel_r: &SiftF1APgReq,
) -> Result<bool, SiftError> {
    if root_r.p[4].is_null()
        || root_r.p[6].is_null()
        || unsafe { list_len(root_r.p[7]) } != 1
        || !root_r.b[2]
    {
        return Ok(false);
    }
    let idx = unsafe { index_open(ii_r.u32s[0], ACCESS_SHARE_LOCK)? };
    let res = (|| -> Result<bool, SiftError> {
        let tid_cols = unsafe { pstrdup(opt_str(idx, 1))? };
        let ord_raw = unsafe { opt_str(idx, 11) };
        let ord_cols = unsafe {
            pstrdup(if ord_raw.is_null() {
                c"".as_ptr()
            } else {
                ord_raw
            })?
        };
        let mut rti = SiftF1APgReq::sub(0).i(1, 6).i(2, 5).p(0, idx);
        unsafe { call1_infallible(0, &mut rti) };
        let qn = root_r.p[6];
        let qni = unsafe { node_inspect(qn) };
        let quals = if qni.i32s[2] == TAG_BOOL_EXPR && qni.b[0] {
            qni.p[1]
        } else if qni.i32s[2] == TAG_LIST {
            qn
        } else {
            unsafe { bms_op_ptr(10, qn, ptr::null_mut(), 0)? }
        };
        let mut rrte = SiftF1APgReq::sub(1)
            .i(1, 5)
            .i(2, 3)
            .p(0, root)
            .u(0, rel_r.u32s[0]);
        unsafe { call1_infallible(1, &mut rrte) };
        let heapid = rrte.u32s[1];
        let nq = unsafe { list_len(quals) };
        for i in 0..nq {
            let qual = unsafe { list_nth_ptr(quals, i) };
            if !unsafe { point_lookup_qual(qual, ii_r, rel_r, heapid, tid_cols, ord_cols)? } {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    let _ = unsafe { index_close(idx, NO_LOCK) };
    res
}

unsafe fn plain_index_for_rows_only(
    root: *mut c_void,
    root_r: &SiftF1APgReq,
    ii: *mut c_void,
    ii_r: &SiftF1APgReq,
    rel_r: &SiftF1APgReq,
    env: &CostEnv,
) -> Result<(), SiftError> {
    if ii_r.u32s[1] != env.col_am_oid {
        return Ok(());
    }
    let engine = unsafe { pg_oid_query(0, ii_r.u32s[0], 0, 0, ptr::null_mut())? };
    let agg_query = root_r.b[1];
    if engine == u32::from(SIFT_FORMAT_MAJOR) {
        if !agg_query && !root_r.b[3] {
            return Ok(());
        }
        let opc = ii_r.p[7].cast::<u32>();
        for i in 0..ii_r.i32s[2] as usize {
            if unsafe { *opc.add(i) } != ANYELEMENTOID {
                return Ok(());
            }
        }
        if !unsafe { index_holds_columns_read(root_r, ii_r, rel_r.u32s[0])? }
            || unsafe { point_lookup_only(root, root_r, ii_r, rel_r)? }
        {
            return Ok(());
        }
        let mut rdis = SiftF1APgReq::sub(1).i(1, 2).p(0, ii).b(2, true).b(3, true);
        unsafe { call1_infallible(1, &mut rdis) };
    } else if engine == SIFT_FORMAT2_MAJOR as u32
        && env.enable_agg
        && agg_query
        && !root_r.b[4]
        && unsafe { pg_bool_query(1, root, ii_r.p[1])? }
        && !unsafe { pg_bool_query(2, root_r.p[6], ptr::null_mut())? }
        && !unsafe { pg_bool_query(3, root_r.p[4], ptr::null_mut())? }
        && !unsafe { pg_bool_query(3, root_r.p[3], ptr::null_mut())? }
        && unsafe { index_holds_columns_read(root_r, ii_r, rel_r.u32s[0])? }
    {
        let mut rdis = SiftF1APgReq::sub(1).i(1, 2).p(0, ii).b(2, true);
        unsafe { call1_infallible(1, &mut rdis) };
    }
    Ok(())
}

pub(crate) unsafe fn adjust_indexes_impl(
    root: *mut c_void,
    rel: *mut c_void,
) -> Result<(), SiftError> {
    let env = unsafe { cost_env() };
    let mut rroot = SiftF1APgReq::sub(1).i(1, 4).p(0, root);
    unsafe { call1_infallible(1, &mut rroot) };
    let mut rrel = SiftF1APgReq::sub(1).i(1, 3).p(0, rel);
    unsafe { call1_infallible(1, &mut rrel) };
    let mut list = rrel.p[3];
    let mut i = 0i32;
    while i < unsafe { list_len(list) } {
        let ii = unsafe { list_nth_ptr(list, i) };
        let mut rii = SiftF1APgReq::sub(1).i(1, 2).p(0, ii);
        unsafe { call1_infallible(1, &mut rii) };
        if rii.u32s[1] == env.col_am_oid {
            if !rii.b[0] {
                let idx = unsafe { index_open(rii.u32s[0], NO_LOCK)? };
                let jres = unsafe { is_scope_journal_rel(idx) };
                let _ = unsafe { index_close(idx, NO_LOCK) };
                if jres? {
                    list = unsafe { bms_op_ptr(11, list, ptr::null_mut(), i)? };
                    let mut rset = SiftF1APgReq::sub(1).i(1, 3).p(0, rel).p(7, list).b(0, true);
                    unsafe { call1_infallible(1, &mut rset) };
                    continue;
                }
            }
            unsafe { plain_index_for_rows_only(root, &rroot, ii, &rii, &rrel, &env)? };
            if !env.enable_col_scan {
                let mut rdis = SiftF1APgReq::sub(1).i(1, 2).p(0, ii).b(2, true).b(3, true);
                unsafe { call1_infallible(1, &mut rdis) };
            }
        }
        i += 1;
    }
    Ok(())
}

pub(crate) unsafe fn set_rel_pathlist_impl(
    root: *mut c_void,
    rel: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { add_address_paths(root, rel)? };
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { r3_d_add_ordered_paths_pg_try(root, rel, &mut eb) };
    check_host_st(st, &eb)
}

pub(crate) unsafe fn r3_d_scan_init_pg() {
    let mut r = SiftF1APgReq::sub(0).i(1, 1);
    // SAFETY: installs `col_scan` rel-info hook and `set_rel_pathlist_hook`.
    unsafe { call1_infallible(0, &mut r) };
}

/// Public C entrypoint `sift_col_amcostestimate`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_amcostestimate(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    sel: *mut f64,
    corr: *mut f64,
    pages: *mut f64,
) {
    // SAFETY: `ctx` is POD (no `Drop`), matching C's `sift_errctx_push`/`pop`.
    unsafe {
        let mut rp = SiftF1APgReq::sub(1).i(1, 1).p(0, path);
        call1_infallible(1, &mut rp);
        let mut rii = SiftF1APgReq::sub(1).i(1, 2).p(0, rp.p[1]);
        call1_infallible(1, &mut rii);
        let mut ctx: CErrCtx = core::mem::zeroed();
        sift_errctx_push(&mut ctx, rii.u32s[0]);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_amcostestimate(root, path, loop_count, startup, total, sel, corr, pages, eb)
        });
        sift_errctx_pop(&mut ctx);
    }
}

/// Public C entrypoint `sift_col_add_ordered_paths`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_add_ordered_paths(root: *mut c_void, rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r3_d_add_ordered_paths_pg_try(root, rel, eb)
        });
    }
}
