//! Rust PG leaf wrappers replacing `r3_a_*` from `f1_pg_reader.c` and `f1_pg_store_ops.c`
//! (part 1: reader, src_wide, widescan, reader_unit, reader_meta, srcfold).

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::ws::{
    SiftCRunC, SiftColLeafMemoC, SiftColUnitC, SiftColWTestC, SiftSrcBoundC, SiftSrcDictC,
};
use crate::col::pg_prim::sift_cpg_mcxt_create;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::src_zone::{SiftSrcPruneC, SiftSrcZoneTestsC};

use crate::scan::unit::sift_rs_col_unit_allvisible;
use crate::scan::view_mem::sift_col_view_export;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;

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

use crate::core::wide::sift_col_w128_to_decimal;
use crate::table::col::runs::sift_crun_head_counts;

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
    unsafe { pg::reltuples(rel.cast_mut()) }
}

#[inline]
pub(crate) unsafe fn r3_a_dict_full_cb()
-> unsafe extern "C" fn(gctx: *const c_void, self_ptr: *mut SiftSrcDictC) {
    let p = unsafe { pg::a_dict_full_cb() } as usize;

    unsafe { *(ptr::from_ref(&p).cast::<unsafe extern "C" fn(*const c_void, *mut SiftSrcDictC)>()) }
}

pub(crate) unsafe fn r3_a_srcdict_get_try(
    dict: *const SiftSrcDictC,
    code: u32,
    len: *mut u32,
    buf: *mut c_char,
) -> Result<*const c_char, sift_host::SiftError> {
    let c = unsafe {
        pg::dict_get(
            dict.cast_mut().cast(),
            u64::from(code),
            len.cast(),
            buf.cast(),
        )
    }?;
    Ok(c as *const c_char)
}

#[inline]
pub(crate) unsafe fn r3_a_w128_to_decimal(hi: i64, lo: i64, scale: c_int, out: *mut c_char) {
    let v = (i128::from(hi) << 64) | i128::from((lo as u64) ^ (1u64 << 63));
    let _ =
        unsafe { sift_col_w128_to_decimal(crate::core::wide::SiftW128C::from_i128(v), scale, out) };
}

pub(crate) unsafe fn r3_a_text_numeric_try(
    txt: *const c_char,
    out: *mut u8,
) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::numeric_input(txt.cast_mut().cast(), out.cast()) }?;
    Ok(c as u32)
}

pub(crate) unsafe fn r3_a_lanes_interval_try(
    l0: i64,
    l1: i64,
    l2: i64,
    out: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_lanes_interval(l0, l1, l2, out.cast()) }
}

pub(crate) unsafe fn r3_a_ctest_make_try(
    def: *const SiftColDef,
    dict: *mut c_void,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::ctest_make(
            def.cast_mut().cast(),
            dict,
            p.cast_mut().cast(),
            t.cast(),
            err,
        )
    }
    .0
}

#[inline]
pub(crate) unsafe fn r3_a_cseg_meta(
    seg: *const c_void,
    schema_out: *mut *const SiftColSchema,
    nsb_out: *mut u32,
) {
    let s = unsafe { &*seg.cast::<crate::seg::SiftColSegmentC>() };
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
    let call = unsafe { pg::raw::colw_alts(t.cast_mut().cast(), alt.cast(), npred.cast(), err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c as i64 as c_int) }
}

pub(crate) unsafe fn r3_a_num_class_try(d: usize) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::datum_get_numeric(d as u64) }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn r3_a_numeric_wide_key_try(
    scale: c_int,
    d: usize,
    round: c_int,
) -> Result<(c_int, i64, i64), sift_host::SiftError> {
    let (mut hi, mut lo) = (0i64, 0i64);
    let c = unsafe {
        pg::col_numeric_wide_key(
            i64::from(scale),
            d as u64,
            i64::from(round),
            (&raw mut hi).cast(),
            (&raw mut lo).cast(),
        )
    }?;
    Ok((c as i64 as c_int, hi, lo))
}

pub(crate) unsafe fn r3_a_datum_values_try(
    def: *const SiftColDef,
    d: usize,
    lanes: *mut SiftColValueC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_datum_values(def.cast_mut().cast(), d as u64, lanes.cast()) }
}

pub(crate) unsafe fn r3_a_interval_lanes_try(
    d: usize,
    l0: *mut i64,
    l1: *mut i64,
    l2: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_interval_lanes(d as u64, l0.cast(), l1.cast(), l2.cast()) };
    Ok(())
}

pub(crate) unsafe fn r3_a_numeric_image_try(
    d: usize,
    len: *mut u32,
    dscale: *mut i32,
) -> Result<*const u8, sift_host::SiftError> {
    let c = unsafe { pg::col_numeric_image(d as u64, len.cast(), dscale.cast()) }?;
    Ok(c as *const u8)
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
    unsafe {
        pg::raw::col_shape_test(
            def.cast_mut().cast(),
            u64::from(typid),
            i64::from(op),
            d as u64,
            mcxt.cast(),
            t.cast(),
            err,
        )
    }
    .0
}

pub(crate) unsafe fn r3_a_shape_apply_try(
    unit: *const SiftColUnitC,
    t: *const SiftColWTestC,
    sel: *mut crate::abi::ws::SiftColSelC,
) -> Result<bool, sift_host::SiftError> {
    let c =
        unsafe { pg::col_shape_apply(unit.cast_mut().cast(), t.cast_mut().cast(), sel.cast()) }?;
    Ok(c != 0)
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
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::col_unit_net_rows(unit.cast()) }?;
    Ok(c as i64 as c_int)
}

#[inline]
pub(crate) unsafe fn r3_a_crun_head_info(
    r: *const SiftCRunC,
    nlo: *mut u32,
    nhi: *mut u32,
) -> bool {
    let rr = unsafe { &*r.cast::<crate::table::col::runs::SiftCRunC>() };
    if rr.heads == 0 {
        return false;
    }
    unsafe { sift_crun_head_counts(rr.heads, rr.n, nlo, nhi) };
    true
}

#[inline]
pub(crate) unsafe fn r3_a_tupdesc_attname(desc: *const c_void, attno: c_int) -> *const c_char {
    unsafe { pg::reader_attname(desc.cast_mut(), i64::from(attno)) as *const c_char }
}

pub(crate) unsafe fn r3_a_def_typid_try(
    desc: *const c_void,
    def: *const SiftColDef,
) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::col_def_typid(desc.cast_mut(), def.cast_mut().cast()) };
    Ok(c as u32)
}

pub(crate) unsafe fn r3_a_list_append_str_try(
    list: *mut c_void,
    s: *const c_char,
    len: usize,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::lappend(list, true, s.cast_mut().cast(), len as u64) }?;
    Ok(c)
}

pub(crate) unsafe fn r3_a_list_append_ptr_try(
    list: *mut c_void,
    p: *mut c_void,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::lappend(list, false, p, 0) }?;
    Ok(c)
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
    let (st, c) = unsafe { pg::raw::col_index_defs(index, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *heapoid = c.0 as u32;
            *natts = c.1 as c_int;
            *ncols = c.2 as c_int;
            *cols = c.3.cast();
            *tupdesc = c.4;
        }
    }
    st
}

pub(crate) unsafe fn r3_a_col_att_expr_try(
    index: *mut c_void,
    attno: c_int,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::col_att_expr(index, i64::from(attno)) }?;
    Ok(c)
}

#[inline]
pub(crate) unsafe fn r3_a_inval_counter() -> u64 {
    unsafe { pg::a_inval_counter() }
}

pub(crate) unsafe fn r3_a_col_index_meta_try(
    index: *mut c_void,
    memo: *mut SiftColLeafMemoC,
    ncols_out: *mut c_int,
    cols_out: *mut *const SiftColDef,
    stats_out: *mut [u8; 80],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::col_index_meta(index, memo.cast(), stats_out.cast(), err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ncols_out = c.0 as c_int;
            *cols_out = c.1.cast();
        }
    }
    st
}

pub(crate) unsafe fn r3_a_col_scan_note_try(
    index: *mut c_void,
    cs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let settings = unsafe { pg::maintenance_settings(index, 0, 0) };
    if settings.8 && settings.9 {
        return unsafe { pg::raw::scans_note(index, cs, err).0 };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_a_col_view_export_try(
    cs: *const c_void,
    buf: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_col_view_export(cs, buf) };
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_a_col_maint_tick_try(
    indexoid: u32,
    dirty_rows: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_maint_tick(u64::from(indexoid), dirty_rows) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_srczone_preds_try(
    zones: *mut SiftSrcZoneTestsC,
    mcxt: *mut HostMemCtx,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
    preds: *mut SiftColPredC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe {
        pg::srczone_preds(
            zones.cast(),
            mcxt.cast(),
            prune.cast_mut().cast(),
            i64::from(nprune),
            preds.cast(),
        )
    }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn r3_a_col_unit_split_try(
    cs: *mut c_void,
    unit: *const SiftColUnitC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_unit_split(cs, unit.cast_mut().cast()) }
}

pub(crate) unsafe fn r3_a_col_unit_bridge_may_try(
    unit: *const SiftColUnitC,
    bridge: *const c_void,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let call = (sift_abi::SiftStatus::Ok, unsafe {
        pg::col_unit_bridge_may(unit.cast_mut().cast(), bridge.cast_mut())
    });
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c != 0) }
}

pub(crate) unsafe fn r3_a_srcfold_bounds_try(
    quals: *const c_void,
    bound: *mut SiftSrcBoundC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::srcfold_range(false, quals.cast_mut(), 0, 0, bound.cast()) }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn r3_a_srcfold_range_try(
    quals: *const c_void,
    set: c_int,
    idx: c_int,
    bd: *mut SiftSrcBoundC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe {
        pg::srcfold_range(
            true,
            quals.cast_mut(),
            i64::from(set),
            i64::from(idx),
            bd.cast(),
        )
    }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn r3_a_rd_nsb_try(
    rd: *const c_void,
    src: *mut c_void,
) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::reader_nsb(rd.cast_mut(), src) }?;
    Ok(c as u32)
}
