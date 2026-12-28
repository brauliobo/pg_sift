pub(crate) use crate::abi::consts::{SCV_I32, SCV_I64};
use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    SiftAggJsonValueC, SiftF1ScanC, SiftSrcBoundC, SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC,
};
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use crate::leaf::reader_vtables::SiftF1ReaderOpsC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
#[repr(C)]
pub(crate) struct SrcKeysC {
    pub(crate) s: *const SiftF1SrcC,
    pub(crate) bound: *const SiftSrcBoundC,
    pub(crate) nbound: c_int,
}
pub(crate) unsafe fn bound_keys_cb_rs(
    leaf: c_int,
    arg: *const SrcKeysC,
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
pub(crate) unsafe fn rd_begin_try(
    rd: *const c_void,
    src: *mut u8,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::reader_begin(
            rd.cast_mut().cast(),
            src.cast(),
            u64::from(sb_lo),
            u64::from(sb_hi),
            prune.cast_mut().cast(),
            i64::from(nprune),
        )
    }
}
pub(crate) unsafe fn rd_filter_types_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::reader_filter_types(
            rd.cast_mut().cast(),
            src.cast(),
            unit.cast_mut().cast(),
            i64::from(leaf),
            u64::from(types),
            bits.cast(),
            known.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn list_length(l: *const sift_abi::PgList) -> c_int {
    if l.is_null() {
        return 0;
    }
    unsafe { *(l.byte_add(4).cast::<c_int>()) }
}
#[inline]
pub(crate) unsafe fn list_nth(l: *const sift_abi::PgList, i: c_int) -> *mut c_void {
    if l.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let cells = *(l.byte_add(16).cast::<*const *mut c_void>());
        *cells.add(i as usize)
    }
}
pub(crate) unsafe fn list_path_prefix_eq_try(
    path: *const sift_abi::PgList,
    lpath: *const sift_abi::PgList,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::equal(path.cast_mut().cast(), lpath.cast_mut().cast()) }?;
    Ok(c != 0)
}
#[inline]
pub(crate) unsafe fn list_last_str(path: *const sift_abi::PgList) -> *const c_char {
    unsafe { pg::str_val(path.cast_mut().cast()) as *const c_char }
}
#[inline]
pub(crate) unsafe fn const_val(c_ptr: *const c_void) -> usize {
    unsafe { pg::constvalue(c_ptr.cast_mut().cast()) as usize }
}
#[inline]
pub(crate) fn f8_exact_int(f: f64) -> bool {
    const F8_INT_LIM: f64 = 9_007_199_254_740_992.0;
    f > -F8_INT_LIM && f < F8_INT_LIM && f == (f as i64 as f64)
}
pub(crate) unsafe fn member_payload_try(
    doc: usize,
    path: *const sift_abi::PgList,
    cx: *mut HostMemCtx,
    pay: *mut *const c_char,
    plen: *mut u32,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe {
        pg::datum_get_jsonb_p(
            doc as u64,
            path.cast_mut().cast(),
            cx.cast(),
            pay.cast(),
            plen.cast(),
        )
    }?;
    Ok(c != 0)
}
pub(crate) unsafe fn agg_json_exc_read_try(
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
pub(crate) unsafe fn agg_json_exc_raise_try(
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
pub(crate) fn f1_idx_reader_ptr() -> *const c_void {
    unsafe { (pg::a_f1_idx_reader_ptr() as *const u8).cast() }
}
#[inline]
pub(crate) fn f1_tbl_reader_ptr() -> *const c_void {
    unsafe { (pg::a_f1_tbl_reader_ptr() as *const u8).cast() }
}
pub(crate) struct RdOpenTryArgs<'a0> {
    pub(crate) rd: *const c_void,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) view: *const c_void,
    pub(crate) out: *mut *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn rd_open_try(
    RdOpenTryArgs {
        rd,
        heap,
        index,
        snap,
        cx,
        view,
        out,
        err,
    }: RdOpenTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let call = pg::raw::reader_open(
            rd.cast_mut().cast(),
            heap,
            index.cast(),
            snap,
            cx.cast(),
            view.cast_mut(),
            err,
        );
        cpg_out(call, out, |c| {
            core::ptr::with_exposed_provenance_mut(c as usize)
        })
    }
}
#[inline]
pub(crate) unsafe fn rd_view_size(rd: *const SiftF1ReaderOpsC, src: *mut u8) -> usize {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    unsafe { (ops.view_size)(src.cast()) }
}
pub(crate) unsafe fn rd_close_try(
    rd: *const c_void,
    src: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_close(rd.cast_mut().cast(), src.cast()) }
}
#[inline]
pub(crate) unsafe fn rd_has_zone(rd: *const SiftF1ReaderOpsC) -> bool {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    ops.zone.is_some()
}
pub(crate) unsafe fn rd_next_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *mut SiftSrcUnitC,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::reader_next(rd.cast_mut().cast(), src.cast(), unit.cast()) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn rd_zone_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::reader_zone(
            rd.cast_mut().cast(),
            src.cast(),
            unit.cast_mut().cast(),
            i64::from(leaf),
            z.cast(),
            err,
        )
    }
    .0
}
pub(crate) unsafe fn rd_layout_try(
    rd: *const c_void,
    rel: *mut HostRel,
) -> Result<*const SiftSrcLayoutC, sift_host::SiftError> {
    let c = unsafe { pg::reader_layout(rd.cast_mut().cast(), rel) }?;
    Ok(c as *const SiftSrcLayoutC)
}
pub(crate) unsafe fn rd_stats_try(
    rd: *const c_void,
    rel: *mut HostRel,
    st_out: *mut SiftSrcStatsC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_stats(rd.cast_mut().cast(), rel, st_out.cast()) }
}
#[inline]
pub(crate) unsafe fn rd_super(rd: *const SiftF1ReaderOpsC, src: *mut u8, on: bool) {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    if let Some(f) = ops.super_fn {
        unsafe { f(src.cast(), on) };
    }
}
pub(crate) unsafe fn rd_split_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::reader_split(rd.cast_mut().cast(), src.cast(), unit.cast_mut().cast()) }
}
pub(crate) unsafe fn rd_vet_needed_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
) -> Result<bool, sift_host::SiftError> {
    let c =
        unsafe { pg::reader_vet_needed(rd.cast_mut().cast(), src.cast(), unit.cast_mut().cast()) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn rd_read_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::reader_read(
            rd.cast_mut().cast(),
            src.cast(),
            unit.cast_mut().cast(),
            i64::from(leaf),
            vec.cast(),
            err,
        )
    }
    .0
}
pub(crate) unsafe fn rd_tids_try(
    rd: *const c_void,
    src: *mut u8,
    unit: *const SiftSrcUnitC,
    ords: *const u32,
    n: c_int,
    tids: *mut CItemPointerData,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::reader_tids(
            rd.cast_mut().cast(),
            src.cast(),
            unit.cast_mut().cast(),
            ords.cast_mut().cast(),
            i64::from(n),
            tids.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn rd_select(rd: *const SiftF1ReaderOpsC, src: *mut u8, keep: *const c_void) {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    unsafe { (ops.select)(src.cast(), keep) };
}
#[inline]
pub(crate) unsafe fn rd_elems(
    rd: *const SiftF1ReaderOpsC,
    src: *mut u8,
    elems: *const SiftColPruneC,
) {
    let ops = unsafe { &*rd.cast::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>() };
    if let Some(f) = ops.elems {
        unsafe { f(src.cast(), elems) };
    }
}
#[inline]
pub(crate) unsafe fn col_rel_first_att(index: *mut HostRel, attno: i16) -> c_int {
    unsafe { pg::reader_col_rel(index.cast(), i64::from(attno)) as i64 as c_int }
}
pub(crate) unsafe fn par_morsel_begin_try(
    s: *mut c_void,
    view: *const u64,
    nview: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::fold_begin(s.cast(), u64::from(nview), view.cast_mut().cast(), err) }.0
}
pub(crate) unsafe fn par_morsel_try(
    s: *mut c_void,
    into: *mut c_void,
    first: u32,
    n: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::fold_range(s.cast(), u64::from(first), u64::from(n), into.cast(), err) }.0
}
pub(crate) unsafe fn par_unmatched_try(s: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::fold_unmatched(s.cast(), err) }.0
}
pub(crate) unsafe fn par_end_try(s: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::fold_close(s.cast(), err) }.0
}
pub(crate) unsafe fn zone_compile_quals_try(
    heap: *mut HostRel,
    indexqual: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::parallel_open(cx.cast(), heap, indexqual.cast(), err) };
    unsafe {
        cpg_out(call, out, |c| {
            core::ptr::with_exposed_provenance_mut(c as usize)
        })
    }
}
#[inline]
pub(crate) unsafe fn zone_bind_quals(q: *mut c_void, econtext: *mut sift_abi::PgExprContext) {
    unsafe { pg::ecxt_estate(q.cast(), econtext) };
}
pub(crate) struct ZoneFoldRunTryArgs<'a0> {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) g: *mut c_void,
    pub(crate) host: *mut c_void,
    pub(crate) is_table: bool,
    pub(crate) quals_list: *mut c_void,
    pub(crate) estate: *mut sift_abi::PgExecutorState,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) star: *mut c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) keys: *const SiftF1ScanC,
    pub(crate) next_chunk: *const c_void,
    pub(crate) chunk_arg: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn zone_fold_run_try(
    ZoneFoldRunTryArgs {
        spec,
        g,
        host,
        is_table,
        quals_list,
        estate,
        stats,
        star,
        snap,
        keys,
        next_chunk,
        chunk_arg,
        err,
    }: ZoneFoldRunTryArgs<'_>,
) -> SiftStatus {
    let mut args: [*mut c_void; 11] = [
        spec.cast_mut().cast(),
        g,
        host,
        quals_list,
        estate.cast(),
        stats.cast(),
        star,
        snap.cast(),
        keys.cast_mut().cast(),
        next_chunk.cast_mut(),
        chunk_arg,
    ];
    unsafe { pg::raw::parallel_context(args.as_mut_ptr().cast(), is_table, err) }.0
}
pub(crate) unsafe fn zone_scankey_quals_try(
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe { pg::parallel_quals(index.cast(), keys.cast_mut().cast(), i64::from(nkeys)) }?;
    Ok(c.cast())
}
#[inline]
pub(crate) unsafe fn zone_table_quals(
    q: *const c_void,
    clauses_out: &mut *mut c_void,
    estate_out: &mut *mut sift_abi::PgExecutorState,
) {
    let c = unsafe { pg::estate(q.cast_mut().cast()) };
    *clauses_out = c.1.cast();
    *estate_out = c.2.cast();
}
pub(crate) struct ZoneScanArmsTryArgs {
    pub(crate) cohort: *mut c_void,
    pub(crate) arms: *const c_void,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) keys: *const c_void,
    pub(crate) nkeys: c_int,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) scan: *const SiftF1ScanC,
}
pub(crate) unsafe fn zone_scan_arms_try(
    ZoneScanArmsTryArgs {
        cohort,
        arms,
        heap,
        index,
        keys,
        nkeys,
        snap,
        scan,
    }: ZoneScanArmsTryArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::parallel_scan(
            snap.cast(),
            scan.cast_mut().cast(),
            cohort.cast(),
            arms.cast_mut().cast(),
            index.cast(),
            heap,
            keys as usize as u64,
            i64::from(nkeys),
        )
    }
}
pub(crate) fn collation_is_det_try(collid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::get_collation_isdeterministic(u64::from(collid)) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn deconstruct_text_array_try(
    arg: usize,
    vals: *mut *mut usize,
    nulls: *mut *mut bool,
    n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::deconstruct_array_builtin(arg as u64, vals.cast(), nulls.cast(), n.cast()) }
}
pub(crate) unsafe fn text_datum_slice_try(
    d: usize,
    ptr_out: &mut *const c_char,
    len_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::datum_get_text_pp(d as u64, err);
        if st == SiftStatus::Ok {
            *ptr_out = c.0.cast();
            *len_out = c.1 as u32;
        }
        st
    }
}
pub(crate) fn text_datum_cstring_try(d: usize) -> Result<*mut c_char, sift_host::SiftError> {
    let c = unsafe { pg::text_datum_get_cstring(d as u64) }?;
    Ok(c as *mut c_char)
}
pub(crate) unsafe fn jsonb_key_leaf_try(
    indexoid: u32,
    attno: i16,
    name: *mut c_char,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::key_leaf(u64::from(indexoid), i64::from(attno), name.cast()) }?;
    Ok(c as i64 as c_int)
}
pub(crate) use crate::leaf::expression_hooks::*;
