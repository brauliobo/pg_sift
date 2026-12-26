//! Rust PG leaf wrappers replacing `r3_a_*` from `f1_pg_reader.c` and `f1_pg_store_ops.c`
//! (part 1: reader, src_wide, widescan, reader_unit, reader_meta, srcfold).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::f1::abi::ws::{
    SiftCRunC, SiftColLeafMemoC, SiftColUnitC, SiftColWTestC, SiftSrcBoundC, SiftSrcDictC,
};
use crate::f1::core::ctest::{SiftCTestC, SiftColPredC};
use crate::f1::core::src_zone::{SiftSrcPruneC, SiftSrcZoneTestsC};
use crate::f1::leaf::leaf_b3::{b3_op, b3_q};
use crate::f1::maint::b2_mrg_exports::sift_col_scan_note;
use crate::f1::scan::unit::sift_rs_col_unit_allvisible;
use crate::f1::scan::view_mem::sift_col_view_export;
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_mcxt_create};

const B3_COLS_STR: u8 = 4;
const B3_COLT_BYTEA: u8 = 9;
const B3_COLT_UUID: u8 = 13;
const B3_COLT_MONEY: u8 = 15;
const B3_COLT_VARLENA: u8 = 19;
const B3_COLT_MACADDR: u8 = 20;
const B3_COLT_MACADDR8: u8 = 21;
const B3_COLT_TIMETZ: u8 = 22;
const B3_COLD_SHAPE: u16 = 0x0004;
const B3_COLD_NET: u16 = 0x0010;

use crate::am_table_ffi::f1_runs::sift_crun_head_counts;
use crate::f1::core::wide::sift_col_w128_to_decimal;

pub(crate) unsafe fn r3_a_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_mcxt_create(parent.cast(), name, false, out.cast(), err) }
}

#[inline]
pub(crate) unsafe fn r3_a_rel_tuples(rel: *const c_void) -> f64 {
    let (_, mut q) = crate::f1_cpg_q!(b3_q, 1, p[0] = rel.cast_mut());
    q.d[0]
}

#[inline]
pub(crate) unsafe fn r3_a_dict_full_cb()
-> unsafe extern "C" fn(gctx: *const c_void, self_ptr: *mut SiftSrcDictC) {
    let mut q = CpgCall::default();
    let p = unsafe { b3_q(2, &mut q) } as usize;
    // SAFETY: `b3_q(2)` returns the exact C function pointer `r3_dict_full`.
    unsafe { *(ptr::from_ref(&p).cast::<unsafe extern "C" fn(*const c_void, *mut SiftSrcDictC)>()) }
}

pub(crate) unsafe fn r3_a_srcdict_get_try(
    dict: *const SiftSrcDictC,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(
        b3_op,
        2,
        err,
        p[0] = dict.cast_mut().cast(),
        u[0] = u64::from(code),
        p[1] = len.cast(),
        p[2] = buf.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *const c_char };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_w128_to_decimal(hi: i64, lo: i64, scale: c_int, out: *mut c_char) {
    let v = (i128::from(hi) << 64) | i128::from((lo as u64) ^ (1u64 << 63));
    let _ = unsafe {
        sift_col_w128_to_decimal(crate::f1::core::wide::SiftW128C::from_i128(v), scale, out)
    };
}

pub(crate) unsafe fn r3_a_text_numeric_try(
    txt: *const c_char,
    out: *mut u8,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        3,
        err,
        p[0] = txt.cast_mut().cast(),
        p[1] = out.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *len_out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn r3_a_lanes_interval_try(
    l0: i64,
    l1: i64,
    l2: i64,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        4,
        err,
        i[0] = l0,
        i[1] = l1,
        i[2] = l2,
        p[0] = out.cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_ctest_make_try(
    def: *const SiftColDef,
    dict: *mut c_void,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        5,
        err,
        p[0] = def.cast_mut().cast(),
        p[1] = dict,
        p[2] = p.cast_mut().cast(),
        p[3] = t.cast()
    )
    .0
}

#[inline]
pub(crate) unsafe fn r3_a_cseg_meta(
    seg: *const c_void,
    schema_out: *mut *const SiftColSchema,
    nsb_out: *mut u32,
) {
    let s = unsafe { &*seg.cast::<crate::f1::seg::SiftColSegmentC>() };
    unsafe {
        *schema_out = s.schema.cast();
        *nsb_out = s.nsb;
    }
}

pub(crate) unsafe fn r3_a_colw_alts_try(
    t: *const SiftColWTestC,
    alt: *mut *const SiftColPredC,
    npred: *mut c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        6,
        err,
        p[0] = t.cast_mut().cast(),
        p[1] = alt.cast(),
        p[2] = npred.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_num_class_try(
    d: usize,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 7, err, u[0] = d as u64);
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_numeric_wide_key_try(
    scale: c_int,
    d: usize,
    round: c_int,
    hi: *mut i64,
    lo: *mut i64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        8,
        err,
        i[0] = i64::from(scale),
        u[0] = d as u64,
        i[1] = i64::from(round),
        p[0] = hi.cast(),
        p[1] = lo.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_datum_values_try(
    def: *const SiftColDef,
    d: usize,
    lanes: *mut SiftColValueC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        9,
        err,
        p[0] = def.cast_mut().cast(),
        u[0] = d as u64,
        p[1] = lanes.cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_interval_lanes_try(
    d: usize,
    l0: *mut i64,
    l1: *mut i64,
    l2: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        10,
        err,
        u[0] = d as u64,
        p[0] = l0.cast(),
        p[1] = l1.cast(),
        p[2] = l2.cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_numeric_image_try(
    d: usize,
    len: *mut u32,
    dscale: *mut i32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        11,
        err,
        u[0] = d as u64,
        p[0] = len.cast(),
        p[1] = dscale.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *const u8 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_shape_test_try(
    def: *const SiftColDef,
    typid: u32,
    op: c_int,
    d: usize,
    mcxt: *mut HostMemCtx,
    t: *mut SiftColWTestC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        12,
        err,
        p[0] = def.cast_mut().cast(),
        u[0] = u64::from(typid),
        i[0] = i64::from(op),
        u[1] = d as u64,
        p[1] = mcxt.cast(),
        p[2] = t.cast()
    )
    .0
}

pub(crate) unsafe fn r3_a_shape_apply_try(
    unit: *const SiftColUnitC,
    t: *const SiftColWTestC,
    sel: *mut crate::f1::abi::ws::SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(
        b3_op,
        13,
        err,
        p[0] = unit.cast_mut().cast(),
        p[1] = t.cast_mut().cast(),
        p[2] = sel.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_def_is_wide(def: *const SiftColDef) -> bool {
    unsafe { (*def).lanes > 1 }
}
#[inline]
pub(crate) unsafe fn r3_a_def_is_image(def: *const SiftColDef) -> bool {
    let d = unsafe { &*def };
    d.col_type == B3_COLT_VARLENA
        || d.col_type == B3_COLT_MACADDR
        || d.col_type == B3_COLT_MACADDR8
        || d.col_type == B3_COLT_TIMETZ
        || (d.store == B3_COLS_STR && (d.col_type == B3_COLT_UUID || d.col_type == B3_COLT_BYTEA))
}
#[inline]
pub(crate) unsafe fn r3_a_def_arrlen_head(def: *const SiftColDef) -> bool {
    let d = unsafe { &*def };
    d.col_type == B3_COLT_VARLENA && d.lanes == 3 && (d.flags & B3_COLD_SHAPE) == 0
}
#[inline]
pub(crate) unsafe fn r3_a_def_arrlen_lane(def: *const SiftColDef) -> bool {
    let d = unsafe { &*def };
    d.col_type == B3_COLT_VARLENA && d.lane > 0 && (d.flags & B3_COLD_SHAPE) == 0
}
#[inline]
pub(crate) unsafe fn r3_a_def_shape(def: *const SiftColDef) -> c_int {
    let d = unsafe { &*def };
    match (
        d.lane == 0 && d.col_type == B3_COLT_VARLENA && (d.flags & B3_COLD_SHAPE) != 0,
        (d.flags & B3_COLD_NET) != 0,
        d.lanes,
    ) {
        (true, true, _) => 2,
        (true, false, 3) => 1,
        _ => 0,
    }
}
#[inline]
pub(crate) unsafe fn r3_a_def_value_lanes(def: *const SiftColDef) -> c_int {
    let d = unsafe { &*def };
    if unsafe { r3_a_def_arrlen_head(def) || r3_a_def_shape(def) != 0 } || d.lanes < 2 {
        1
    } else {
        c_int::from(d.lanes)
    }
}
#[inline]
pub(crate) unsafe fn r3_a_def_lane_tested(def: *const SiftColDef) -> bool {
    let d = unsafe { &*def };
    d.lane == 0
        && (d.lanes > 0
            || d.col_type == B3_COLT_MONEY
            || (unsafe { r3_a_def_is_image(def) } && d.col_type != B3_COLT_TIMETZ))
}

pub(crate) unsafe fn r3_a_unit_exact_try(
    unit: *const SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_col_unit_allvisible(unit, out, err) }
}

pub(crate) unsafe fn r3_a_unit_net_rows_try(
    unit: *mut SiftColUnitC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(b3_op, 23, err, p[0] = unit.cast());
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_crun_head_info(
    r: *const SiftCRunC,
    nlo: *mut u32,
    nhi: *mut u32,
) -> bool {
    let rr = unsafe { &*r.cast::<crate::am_table_ffi::f1_runs::SiftCRunC>() };
    if rr.heads == 0 {
        return false;
    }
    unsafe { sift_crun_head_counts(rr.heads, rr.n, nlo, nhi) };
    true
}

#[inline]
pub(crate) unsafe fn r3_a_tupdesc_attname(desc: *const c_void, attno: c_int) -> *const c_char {
    let mut q = CpgCall::default();
    q.p[0] = desc.cast_mut();
    q.i[0] = i64::from(attno);
    unsafe { b3_q(4, &mut q) as usize as *const c_char }
}

pub(crate) unsafe fn r3_a_def_typid_try(
    desc: *const c_void,
    def: *const SiftColDef,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        14,
        err,
        p[0] = desc.cast_mut(),
        p[1] = def.cast_mut().cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn r3_a_list_append_str_try(
    list: *mut c_void,
    s: *const c_char,
    len: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        15,
        err,
        p[0] = list,
        p[1] = s.cast_mut().cast(),
        u[0] = len as u64,
        b[0] = true
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

pub(crate) unsafe fn r3_a_list_append_ptr_try(
    list: *mut c_void,
    p: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 15, err, p[0] = list, p[1] = p, b[0] = false);
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_index_meta_copy_try(
    index: *mut c_void,
    heapoid: *mut u32,
    natts: *mut c_int,
    ncols: *mut c_int,
    cols: *mut *const SiftColDef,
    tupdesc: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 16, err, p[0] = index);
    if st == SiftStatus::Ok {
        unsafe {
            *heapoid = c.u[1] as u32;
            *natts = c.i[0] as c_int;
            *ncols = c.i[1] as c_int;
            *cols = c.p[1].cast();
            *tupdesc = c.p[2];
        }
    }
    st
}

pub(crate) unsafe fn r3_a_col_att_expr_try(
    index: *mut c_void,
    attno: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b3_op, 17, err, p[0] = index, i[0] = i64::from(attno));
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_void };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_inval_counter() -> u64 {
    let mut q = CpgCall::default();
    unsafe { b3_q(5, &mut q) }
}

pub(crate) unsafe fn r3_a_col_index_meta_try(
    index: *mut c_void,
    memo: *mut SiftColLeafMemoC,
    ncols_out: *mut c_int,
    cols_out: *mut *const SiftColDef,
    stats_out: *mut [u8; 80],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        18,
        err,
        p[0] = index,
        p[1] = memo.cast(),
        p[3] = stats_out.cast()
    );
    if st == SiftStatus::Ok {
        unsafe {
            *ncols_out = c.i[0] as c_int;
            *cols_out = c.p[2].cast();
        }
    }
    st
}

pub(crate) unsafe fn r3_a_col_scan_note_try(
    index: *mut c_void,
    cs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = cs;
    unsafe { crate::f1::leaf::leaf_b2::b2_op(103, &mut c, err) }
}

pub(crate) unsafe fn r3_a_col_view_export_try(
    cs: *const c_void,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_col_view_export(cs, buf) };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_a_col_maint_tick_try(
    indexoid: u32,
    dirty_rows: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b3_op,
        19,
        err,
        u[0] = u64::from(indexoid),
        i[0] = dirty_rows
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_srczone_preds_try(
    zones: *mut SiftSrcZoneTestsC,
    mcxt: *mut HostMemCtx,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
    preds: *mut SiftColPredC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        20,
        err,
        p[0] = zones.cast(),
        p[1] = mcxt.cast(),
        p[2] = prune.cast_mut().cast(),
        i[0] = i64::from(nprune),
        p[3] = preds.cast()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_col_unit_split_try(
    cs: *mut c_void,
    unit: *const SiftColUnitC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(b3_op, 21, err, p[0] = cs, p[1] = unit.cast_mut().cast()).0
}

pub(crate) unsafe fn r3_a_col_unit_bridge_may_try(
    unit: *const SiftColUnitC,
    bridge: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        22,
        err,
        p[0] = unit.cast_mut().cast(),
        p[1] = bridge.cast_mut()
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_srcfold_bounds_try(
    quals: *const c_void,
    bound: *mut SiftSrcBoundC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        48,
        err,
        p[0] = quals.cast_mut(),
        p[1] = bound.cast(),
        b[0] = false
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_srcfold_range_try(
    quals: *const c_void,
    set: c_int,
    idx: c_int,
    bd: *mut SiftSrcBoundC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b3_op,
        48,
        err,
        p[0] = quals.cast_mut(),
        i[0] = i64::from(set),
        i[1] = i64::from(idx),
        p[1] = bd.cast(),
        b[0] = true
    );
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_rd_nsb_try(
    rd: *const c_void,
    src: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(b3_op, 49, err, i[0] = 3, p[0] = rd.cast_mut(), p[1] = src);
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}
