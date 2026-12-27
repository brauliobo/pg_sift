//! Rust PG leaf wrappers replacing `r3_a_*` from `f1_pg_store_ops.c`
//! (part 2: member/elem, reader ops, par, zone, shape_qual, store_ops execution).

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    SiftAggGranCountsC, SiftAggJsonValueC, SiftF1ScanC, SiftSrcBoundC, SiftSrcUnitC, SiftSrcVecC,
    SiftSrcZoneC,
};
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};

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
    for b in unsafe { sift_pg_base::guard::opt_slice(k.bound, k.nbound.max(0) as usize) } {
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::reader_begin(
            rd.cast_mut(),
            src,
            u64::from(sb_lo),
            u64::from(sb_hi),
            prune.cast_mut().cast(),
            i64::from(nprune),
        )
    }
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::reader_filter_types(
            rd.cast_mut(),
            src,
            unit.cast_mut().cast(),
            i64::from(leaf),
            u64::from(types),
            bits.cast(),
            known.cast(),
        )
    }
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
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::equal(path.cast_mut(), lpath.cast_mut()) }?;
    Ok(c != 0)
}

#[inline]
pub(crate) unsafe fn r3_a_list_last_str(path: *const c_void) -> *const c_char {
    unsafe { pg::str_val(path.cast_mut()) as *const c_char }
}

#[inline]
pub(crate) unsafe fn r3_a_const_val(c_ptr: *const c_void) -> usize {
    unsafe { pg::constvalue(c_ptr.cast_mut()) as usize }
}

#[inline]
pub(crate) unsafe fn r3_a_agg_json_float_int(typid: u32, f: f64, d: *mut usize) -> c_int {
    unsafe { crate::host::sift_agg_json_float_int(typid, f, d.cast()) as c_int }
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
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe {
        pg::datum_get_jsonb_p(
            doc as u64,
            path.cast_mut(),
            cx.cast(),
            pay.cast(),
            plen.cast(),
        )
    }?;
    Ok(c != 0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_agg_json_exc_read_try(
    typid: u32,
    jsonb_cast: bool,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
    v: *mut SiftAggJsonValueC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe {
        pg::agg_json_exception_raise(
            false,
            u64::from(typid),
            jsonb_cast,
            pay.cast_mut().cast(),
            u64::from(plen),
            cx.cast(),
            v.cast(),
        )
    }?;
    Ok(c as i64 as c_int)
}

pub(crate) unsafe fn r3_a_agg_json_exc_raise_try(
    typid: u32,
    jsonb_cast: bool,
    pay: *const c_char,
    plen: u32,
    cx: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::agg_json_exception_raise(
            true,
            u64::from(typid),
            jsonb_cast,
            pay.cast_mut().cast(),
            u64::from(plen),
            cx.cast(),
            core::ptr::null_mut(),
        )
    }
    .map(|_| ())
}

#[inline]
pub(crate) unsafe fn r3_a_f1_idx_reader_ptr() -> *const c_void {
    unsafe { pg::a_f1_idx_reader_ptr() as *const c_void }
}

#[inline]
pub(crate) unsafe fn r3_a_f1_tbl_reader_ptr() -> *const c_void {
    unsafe { pg::a_f1_tbl_reader_ptr() as *const c_void }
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
    let call = unsafe {
        pg::raw::reader_open(
            rd.cast_mut(),
            heap,
            index,
            snap,
            cx.cast(),
            view.cast_mut(),
            err,
        )
    };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c as usize as *mut c_void) }
}

#[inline]
pub(crate) unsafe fn r3_a_rd_view_size(rd: *const c_void, src: *mut c_void) -> usize {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    unsafe { (ops.view_size)(src) }
}

pub(crate) unsafe fn r3_a_rd_view_export_try(
    rd: *const c_void,
    src: *mut c_void,
    buf: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_view_export(rd.cast_mut(), src, buf) }
}

pub(crate) unsafe fn r3_a_rd_close_try(
    rd: *const c_void,
    src: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_close(rd.cast_mut(), src) }
}

#[inline]
pub(crate) unsafe fn r3_a_rd_has_zone(rd: *const c_void) -> bool {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    ops.zone.is_some()
}

pub(crate) unsafe fn r3_a_rd_next_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *mut SiftSrcUnitC,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::reader_next(rd.cast_mut(), src, unit.cast()) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn r3_a_rd_zone_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::reader_zone(
            rd.cast_mut(),
            src,
            unit.cast_mut().cast(),
            i64::from(leaf),
            z.cast(),
            err,
        )
    }
    .0
}

pub(crate) unsafe fn r3_a_rd_layout_try(
    rd: *const c_void,
    rel: *mut c_void,
) -> Result<*const SiftSrcLayoutC, sift_host::SiftError> {
    let c = unsafe { pg::reader_layout(rd.cast_mut(), rel) }?;
    Ok(c as *const SiftSrcLayoutC)
}

pub(crate) unsafe fn r3_a_rd_stats_try(
    rd: *const c_void,
    rel: *mut c_void,
    st_out: *mut SiftSrcStatsC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_stats(rd.cast_mut(), rel, st_out.cast()) }
}

pub(crate) unsafe fn r3_a_rd_pruned_try(
    rd: *const c_void,
    src: *mut c_void,
    out: *mut SiftAggGranCountsC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_pruned(rd.cast_mut(), src, out.cast()) }
}

#[inline]
pub(crate) unsafe fn r3_a_rd_super(rd: *const c_void, src: *mut c_void, on: bool) {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    if let Some(f) = ops.super_fn {
        unsafe { f(src, on) };
    }
}

pub(crate) unsafe fn r3_a_rd_split_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_split(rd.cast_mut(), src, unit.cast_mut().cast()) }
}

pub(crate) unsafe fn r3_a_rd_vet_needed_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::reader_vet_needed(rd.cast_mut(), src, unit.cast_mut().cast()) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn r3_a_rd_read_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::reader_read(
            rd.cast_mut(),
            src,
            unit.cast_mut().cast(),
            i64::from(leaf),
            vec.cast(),
            err,
        )
    }
    .0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_rd_tids_try(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    ords: *const u32,
    n: c_int,
    tids: *mut CItemPointerData,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::reader_tids(
            rd.cast_mut(),
            src,
            unit.cast_mut().cast(),
            ords.cast_mut().cast(),
            i64::from(n),
            tids.cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_a_rd_select(rd: *const c_void, src: *mut c_void, keep: *const c_void) {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    unsafe { (ops.select)(src, keep) };
}

#[inline]
pub(crate) unsafe fn r3_a_rd_elems(
    rd: *const c_void,
    src: *mut c_void,
    elems: *const SiftColPruneC,
) {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    if let Some(f) = ops.elems {
        unsafe { f(src, elems) };
    }
}

#[inline]
pub(crate) unsafe fn r3_a_col_rel_first_att(index: *mut c_void, attno: i16) -> c_int {
    unsafe { pg::reader_col_rel(index, i64::from(attno)) as i64 as c_int }
}

pub(crate) unsafe fn r3_a_par_morsel_begin_try(
    s: *mut c_void,
    view: *const u64,
    nview: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::fold_begin(s, u64::from(nview), view.cast_mut().cast(), err) }.0
}

pub(crate) unsafe fn r3_a_par_morsel_try(
    s: *mut c_void,
    into: *mut c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::fold_range(s, u64::from(first), u64::from(n), into, err) }.0
}

pub(crate) unsafe fn r3_a_par_unmatched_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::fold_unmatched(s, err) }.0
}

pub(crate) unsafe fn r3_a_par_end_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::fold_close(s, err) }.0
}

pub(crate) unsafe fn r3_a_zone_compile_quals_try(
    heap: *mut c_void,
    indexqual: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::parallel_open(cx.cast(), heap, indexqual, err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c as usize as *mut c_void) }
}

#[inline]
pub(crate) unsafe fn r3_a_zone_bind_quals(q: *mut c_void, econtext: *mut c_void) {
    unsafe { pg::ecxt_estate(q, econtext) };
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
    unsafe { pg::raw::parallel_context(args.as_mut_ptr().cast(), is_table, err) }.0
}

pub(crate) unsafe fn r3_a_zone_scankey_quals_try(
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::parallel_quals(index, keys.cast_mut(), i64::from(nkeys)) }?;
    Ok(c)
}

#[inline]
pub(crate) unsafe fn r3_a_zone_table_quals(
    q: *const c_void,
    clauses_out: *mut *mut c_void,
    estate_out: *mut *mut c_void,
) {
    let c = unsafe { pg::estate(q.cast_mut()) };
    unsafe {
        *clauses_out = c.1;
        *estate_out = c.2;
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::parallel_scan(
            snap,
            scan.cast_mut().cast(),
            cohort,
            arms.cast_mut(),
            index,
            heap,
            keys as usize as u64,
            i64::from(nkeys),
        )
    }
}

pub(crate) unsafe fn r3_a_collation_is_det_try(collid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::get_collation_isdeterministic(u64::from(collid)) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn r3_a_deconstruct_text_array_try(
    arg: usize,
    vals: *mut *mut usize,
    nulls: *mut *mut bool,
    n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::deconstruct_array_builtin(arg as u64, vals.cast(), nulls.cast(), n.cast()) }
}

pub(crate) unsafe fn r3_a_text_datum_slice_try(
    d: usize,
    ptr_out: *mut *const c_char,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::datum_get_text_pp(d as u64, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ptr_out = c.0.cast();
            *len_out = c.1 as u32;
        }
    }
    st
}

pub(crate) unsafe fn r3_a_text_datum_cstring_try(
    d: usize,
) -> Result<*mut c_char, sift_host::SiftError> {
    let c = unsafe { pg::text_datum_get_cstring(d as u64) }?;
    Ok(c as *mut c_char)
}

pub(crate) unsafe fn r3_a_jsonb_key_leaf_try(
    indexoid: u32,
    attno: i16,
    name: *mut c_char,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::key_leaf(u64::from(indexoid), i64::from(attno), name.cast()) }?;
    Ok(c as i64 as c_int)
}

pub(crate) use crate::leaf::expression_hooks::*;
