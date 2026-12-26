//! Rust PG leaf wrappers replacing `r3_a_*` from `f1_pg_store_ops.c`
//! (part 2: member/elem, reader ops, par, zone, shape_qual, store_ops execution).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColDef;
use crate::f1::abi::src::SiftF1SrcC;
use crate::f1::abi::ws::{
    SiftAggBatchC, SiftAggGranCountsC, SiftAggJsonValueC, SiftColWTestC, SiftF1RangeC, SiftF1RelC,
    SiftF1ScanC, SiftF1TypeTestC, SiftSrcBoundC, SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC,
    SiftStarPushC,
};
use crate::f1::core::ctest::SiftColPredC;
use crate::f1::core::misc_state::SiftKeyRangeC;
use crate::f1::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::f1::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::f1::leaf::b3_hooks_a::{
    r3_a_colw_alts_try, r3_a_index_meta_copy_try, r3_a_list_append_ptr_try, r3_a_shape_test_try,
};
use crate::f1::leaf::leaf_b1::b1_q;
use crate::f1::leaf::leaf_b3::{b3_op, b3_q};
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_mcxt_current, sift_cpg_palloc};

pub(crate) use crate::abi::consts::{SCV_I32, SCV_I64};
pub(crate) use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_LE, SIFT_COLOP_LT,
};

#[repr(C)]
pub(crate) struct SrcKeysC {
    pub(crate) s: *const SiftF1SrcC,
    pub(crate) bound: *const SiftSrcBoundC,
    pub(crate) nbound: c_int,
}

unsafe extern "C" {
    pub(crate) fn sift_agg_json_float_int(typid: u32, f: f64, d: *mut usize) -> c_int;
}

pub(crate) unsafe fn bound_keys_cb_rs(
    leaf: c_int,
    arg: *const c_void,
    lo: *mut i64,
    hi: *mut i64,
    null_out: *mut bool,
) -> bool {
    let k = unsafe { &*arg.cast::<SrcKeysC>() };
    let s = unsafe { &*k.s };
    let mut found = false;
    let mut cur_lo = i64::MIN;
    let mut cur_hi = i64::MAX;
    unsafe { *null_out = false };
    for i in 0..(k.nbound.max(0) as usize) {
        let b = unsafe { &*k.bound.add(i) };
        let l = s.col_leaf[b.slot as usize];
        if l.is_null() {
            continue;
        }
        let lr = unsafe { &*l };
        if lr.id != leaf || lr.wide || (lr.vtype != SCV_I32 && lr.vtype != SCV_I64) {
            continue;
        }
        if b.has_lo {
            cur_lo = cur_lo.max(b.lo);
        }
        if b.has_hi {
            cur_hi = cur_hi.min(b.hi);
        }
        found = true;
    }
    unsafe {
        *lo = cur_lo;
        *hi = cur_hi;
    }
    found
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_rd_begin_try(
    rd: *const c_void,
    src: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 4,
        p[0] = rd.cast_mut(),
        p[1] = src,
        u[0] = u64::from(sb_lo),
        u[1] = u64::from(sb_hi),
        p[2] = prune.cast_mut().cast(),
        i[1] = i64::from(nprune)
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_rd_filter_types_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 14,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = unit.cast_mut().cast(),
        i[1] = i64::from(leaf),
        u[0] = u64::from(types),
        p[3] = bits.cast(),
        p[4] = known.cast()
    )
    .0
}

#[inline]
pub(crate) unsafe fn r3_a_list_length(l: *const c_void) -> c_int {
    if l.is_null() {
        return 0;
    }
    // SAFETY: PG `List` stores `int length` at byte offset 4.
    unsafe { *(l.cast::<u8>().add(4).cast::<c_int>()) }
}

#[inline]
pub(crate) unsafe fn r3_a_list_nth(l: *const c_void, i: c_int) -> *mut c_void {
    if l.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: PG `List` stores `ListCell *elements` (8-byte union) at byte offset 16.
    unsafe {
        let cells = *(l.cast::<u8>().add(16).cast::<*const *mut c_void>());
        *cells.add(i as usize)
    }
}

pub(crate) unsafe fn r3_a_list_path_prefix_eq_try(
    path: *const c_void,
    lpath: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(
        b3_op,
        50,
        err,
        p[0] = path.cast_mut(),
        p[1] = lpath.cast_mut()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_list_last_str(path: *const c_void) -> *const c_char {
    let mut q = CpgCall::default();
    q.p[0] = path.cast_mut();
    unsafe { b3_q(8, &mut q) as usize as *const c_char }
}

#[inline]
pub(crate) unsafe fn r3_a_const_val(c_ptr: *const c_void) -> usize {
    let mut q = CpgCall::default();
    q.p[0] = c_ptr.cast_mut();
    unsafe { b3_q(9, &mut q) as usize }
}

#[inline]
pub(crate) unsafe fn r3_a_agg_json_float_int(typid: u32, f: f64, d: *mut usize) -> c_int {
    unsafe { sift_agg_json_float_int(typid, f, d) }
}

#[inline]
pub(crate) unsafe fn r3_a_f8_exact_int(f: f64) -> bool {
    const F8_INT_LIM: f64 = 9_007_199_254_740_992.0;
    f > -F8_INT_LIM && f < F8_INT_LIM && f == (f as i64 as f64)
}

pub(crate) unsafe fn r3_a_member_payload_try(
    doc: usize,
    path: *const c_void,
    cx: *mut HostMemCtx,
    pay: *mut *const c_char,
    plen: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        51,
        err,
        u[0] = doc as u64,
        p[0] = path.cast_mut(),
        p[1] = cx.cast(),
        p[2] = pay.cast(),
        p[3] = plen.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_agg_json_exc_read_try(
    typid: u32,
    jsonb_cast: bool,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
    v: *mut SiftAggJsonValueC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        52,
        err,
        b[0] = false,
        b[1] = jsonb_cast,
        u[0] = u64::from(typid),
        u[1] = u64::from(plen),
        p[0] = pay.cast_mut().cast(),
        p[1] = cx.cast(),
        p[2] = v.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_agg_json_exc_raise_try(
    typid: u32,
    jsonb_cast: bool,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        52,
        err,
        b[0] = true,
        b[1] = jsonb_cast,
        u[0] = u64::from(typid),
        u[1] = u64::from(plen),
        p[0] = pay.cast_mut().cast(),
        p[1] = cx.cast()
    )
    .0
}

#[inline]
pub(crate) unsafe fn r3_a_f1_idx_reader_ptr() -> *const c_void {
    let mut q = CpgCall::default();
    q.i[0] = 0;
    unsafe { b3_q(10, &mut q) as usize as *const c_void }
}

#[inline]
pub(crate) unsafe fn r3_a_f1_tbl_reader_ptr() -> *const c_void {
    let mut q = CpgCall::default();
    q.i[0] = 1;
    unsafe { b3_q(10, &mut q) as usize as *const c_void }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_rd_open_try(
    rd: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    cx: *mut HostMemCtx,
    view: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 0,
        p[0] = rd.cast_mut(),
        p[1] = heap,
        p[2] = index,
        p[3] = snap,
        p[4] = cx.cast(),
        p[5] = view.cast_mut()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_rd_view_size(rd: *const c_void, src: *mut c_void) -> usize {
    let ops = unsafe { &*rd.cast::<crate::f1::leaf::b3_vtables::SiftF1ReaderOpsC>() };
    unsafe { (ops.view_size)(src) }
}

pub(crate) unsafe fn r3_a_rd_view_export_try(
    rd: *const c_void,
    src: *mut c_void,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 1,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = buf
    )
    .0
}

pub(crate) unsafe fn r3_a_rd_close_try(
    rd: *const c_void,
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(b3_op, 49, err, i[0] = 2, p[0] = rd.cast_mut(), p[1] = src).0
}

#[inline]
pub(crate) unsafe fn r3_a_rd_has_zone(rd: *const c_void) -> bool {
    let ops = unsafe { &*rd.cast::<crate::f1::leaf::b3_vtables::SiftF1ReaderOpsC>() };
    ops.zone.is_some()
}

pub(crate) unsafe fn r3_a_rd_next_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *mut SiftSrcUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 5,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = unit.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_rd_zone_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { rd_unit_leaf_op(6, rd, src, unit.cast(), leaf, z.cast(), err) }
}

unsafe fn rd_unit_leaf_op(
    mode: i64,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    out_p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = mode,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = unit.cast_mut(),
        i[1] = i64::from(leaf),
        p[3] = out_p
    )
    .0
}

pub(crate) unsafe fn r3_a_rd_layout_try(
    rd: *const c_void,
    rel: *mut c_void,
    out: *mut *const SiftSrcLayoutC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 49, err, i[0] = 7, p[0] = rd.cast_mut(), p[1] = rel);
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *const SiftSrcLayoutC };
    }
    st
}

pub(crate) unsafe fn r3_a_rd_stats_try(
    rd: *const c_void,
    rel: *mut c_void,
    st_out: *mut SiftSrcStatsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 8,
        p[0] = rd.cast_mut(),
        p[1] = rel,
        p[2] = st_out.cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_rd_pruned_try(
    rd: *const c_void,
    src: *mut c_void,
    out: *mut SiftAggGranCountsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 9,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = out.cast()
    )
    .0
}

#[inline]
pub(crate) unsafe fn r3_a_rd_super(rd: *const c_void, src: *mut c_void, on: bool) {
    let ops = unsafe { &*rd.cast::<crate::f1::leaf::b3_vtables::SiftF1ReaderOpsC>() };
    if let Some(f) = ops.super_fn {
        unsafe { f(src, on) };
    }
}

pub(crate) unsafe fn r3_a_rd_split_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 10,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = unit.cast_mut().cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_rd_vet_needed_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 11,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = unit.cast_mut().cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_rd_read_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { rd_unit_leaf_op(12, rd, src, unit.cast(), leaf, vec.cast(), err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_rd_tids_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    ords: *const u32,
    n: c_int,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        49,
        err,
        i[0] = 13,
        p[0] = rd.cast_mut(),
        p[1] = src,
        p[2] = unit.cast_mut().cast(),
        p[3] = ords.cast_mut().cast(),
        i[1] = i64::from(n),
        p[4] = tids.cast()
    )
    .0
}

#[inline]
pub(crate) unsafe fn r3_a_rd_select(rd: *const c_void, src: *mut c_void, keep: *const c_void) {
    let ops = unsafe { &*rd.cast::<crate::f1::leaf::b3_vtables::SiftF1ReaderOpsC>() };
    unsafe { (ops.select)(src, keep) };
}

#[inline]
pub(crate) unsafe fn r3_a_rd_elems(
    rd: *const c_void,
    src: *mut c_void,
    elems: *const SiftColPruneC,
) {
    let ops = unsafe { &*rd.cast::<crate::f1::leaf::b3_vtables::SiftF1ReaderOpsC>() };
    if let Some(f) = ops.elems {
        unsafe { f(src, elems) };
    }
}

#[inline]
pub(crate) unsafe fn r3_a_col_rel_first_att(index: *mut c_void, attno: i16) -> c_int {
    let mut q = CpgCall::default();
    q.p[0] = index;
    q.i[0] = i64::from(attno);
    unsafe { b3_q(12, &mut q) as i64 as c_int }
}

pub(crate) unsafe fn r3_a_par_morsel_begin_try(
    s: *mut c_void,
    view: *const u64,
    nview: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        53,
        err,
        i[0] = 0,
        p[0] = s,
        p[1] = view.cast_mut().cast(),
        u[0] = u64::from(nview)
    )
    .0
}

pub(crate) unsafe fn r3_a_par_morsel_try(
    s: *mut c_void,
    into: *mut c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        53,
        err,
        i[0] = 1,
        p[0] = s,
        p[1] = into,
        u[0] = u64::from(first),
        u[1] = u64::from(n)
    )
    .0
}

pub(crate) unsafe fn r3_a_par_unmatched_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    crate::f1_cpg_op!(b3_op, 53, err, i[0] = 2, p[0] = s).0
}

pub(crate) unsafe fn r3_a_par_end_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    crate::f1_cpg_op!(b3_op, 53, err, i[0] = 3, p[0] = s).0
}

pub(crate) unsafe fn r3_a_zone_compile_quals_try(
    heap: *mut c_void,
    indexqual: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        54,
        err,
        i[0] = 0,
        p[0] = heap,
        p[1] = indexqual,
        p[2] = cx.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_zone_bind_quals(q: *mut c_void, econtext: *mut c_void) {
    let (_, mut c) = crate::f1_cpg_q!(b3_q, 13, i[0] = 0, p[0] = q, p[1] = econtext);
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_zone_fold_run_try(
    spec: *const c_void,
    g: *mut c_void,
    host: *mut c_void,
    is_table: bool,
    quals_list: *mut c_void,
    estate: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    snap: *mut c_void,
    keys: *const SiftF1ScanC,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut args: [*mut c_void; 11] = [
        spec.cast_mut(),
        g,
        host,
        quals_list,
        estate,
        stats,
        star,
        snap,
        keys.cast_mut().cast(),
        next_chunk.cast_mut(),
        chunk_arg,
    ];
    crate::f1_cpg_op!(
        b3_op,
        54,
        err,
        i[0] = 1,
        b[0] = is_table,
        p[0] = args.as_mut_ptr().cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_zone_scankey_quals_try(
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        54,
        err,
        i[0] = 2,
        p[0] = index,
        p[1] = keys.cast_mut(),
        i[1] = i64::from(nkeys)
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_zone_table_quals(
    q: *const c_void,
    clauses_out: *mut *mut c_void,
    estate_out: *mut *mut c_void,
) {
    let (_, c) = crate::f1_cpg_q!(b3_q, 13, i[0] = 1, p[0] = q.cast_mut());
    unsafe {
        *clauses_out = c.p[1];
        *estate_out = c.p[2];
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_zone_scan_arms_try(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    snap: *mut c_void,
    scan: *const SiftF1ScanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        54,
        err,
        i[0] = 3,
        p[0] = cohort,
        p[1] = arms.cast_mut(),
        p[2] = heap,
        p[3] = index,
        u[0] = keys as usize as u64,
        i[1] = i64::from(nkeys),
        p[4] = snap,
        p[5] = scan.cast_mut().cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_collation_is_det_try(
    collid: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 55, err, i[0] = 0, u[0] = u64::from(collid));
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_deconstruct_text_array_try(
    arg: usize,
    vals: *mut *mut usize,
    nulls: *mut *mut bool,
    n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        55,
        err,
        i[0] = 1,
        u[0] = arg as u64,
        p[0] = vals.cast(),
        p[1] = nulls.cast(),
        p[2] = n.cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_text_datum_slice_try(
    d: usize,
    ptr_out: *mut *const c_char,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 55, err, i[0] = 2, u[0] = d as u64);
    if st == SiftStatus::Ok {
        unsafe {
            *ptr_out = c.p[0].cast();
            *len_out = c.u[1] as u32;
        }
    }
    st
}

pub(crate) unsafe fn r3_a_text_datum_cstring_try(
    d: usize,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 55, err, i[0] = 3, u[0] = d as u64);
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_char };
    }
    st
}

pub(crate) unsafe fn r3_a_jsonb_key_leaf_try(
    indexoid: u32,
    attno: i16,
    name: *mut c_char,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(
        b3_op,
        55,
        err,
        i[0] = 4,
        u[0] = u64::from(indexoid),
        i[1] = i64::from(attno),
        p[0] = name.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) use crate::f1::leaf::b3_hooks_a3::*;
