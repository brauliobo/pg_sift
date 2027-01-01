pub(crate) use crate::abi::consts::{SCV_I32, SCV_I64};
use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{SiftAggJsonValueC, SiftF1ScanC, SiftSrcBoundC, SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC};
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::leaf::pg;
use crate::leaf::reader_vtables::SiftF1ReaderOpsC;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::bits::RowMask;
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::{
    F1ParScan, SiftAggFuseCohort, SiftAggGroup, SiftAggScanArm, SiftAggScanStats, SiftAggSpec, SiftStoreQuals,
};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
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
#[inline]
pub(crate) unsafe fn list_length(l: *const sift_abi::PgList) -> c_int {
    // SAFETY: caller passes null or a valid PostgreSQL `List`.
    unsafe { sift_pg_base::pg::list_len(l) as c_int }
}
pub(crate) unsafe fn list_path_prefix_eq_try(
    path: *const sift_abi::PgList,
    lpath: *const sift_abi::PgList,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let n = sift_pg_base::sys::pg_list_len(path.cast()) as i32;
            sift_pg_base::pg::server::equal(
                sift_pg_base::pg::server::list_copy_head(path.cast_mut(), n - 1).cast(),
                lpath.cast(),
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn list_last_str(path: *const sift_abi::PgList) -> *const c_char {
    unsafe { pg::str_val(path) as *const c_char }
}
#[inline]
pub(crate) unsafe fn const_val(c_ptr: *const sift_pg_base::sys::pg::Const) -> usize {
    unsafe { sift_pg_base::sys::pg_const_value(c_ptr.cast()) as usize }
}
#[inline]
pub(crate) fn f8_exact_int(f: f64) -> bool {
    const F8_INT_LIM: f64 = 9_007_199_254_740_992.0;
    f > -F8_INT_LIM && f < F8_INT_LIM && f == (f as i64 as f64)
}
pub(crate) unsafe fn member_payload_try(
    doc: usize,
    path: *const sift_abi::PgList,
    cx: &HostMemCtx,
    pay: *mut *const c_char,
    plen: *mut u32,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::datum_get_jsonb_p(doc as u64, path, cx.as_ptr().cast(), pay.cast(), plen.cast()) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn agg_json_exc_read_try(
    typid: u32,
    jsonb_cast: bool,
    pay: *const c_char,
    plen: u32,
    cx: &HostMemCtx,
    v: *mut SiftAggJsonValueC,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe {
        pg::agg_json_exception_raise(
            false,
            u64::from(typid),
            jsonb_cast,
            pay,
            u64::from(plen),
            cx.as_ptr().cast(),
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
    cx: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::agg_json_exception_raise(
            true,
            u64::from(typid),
            jsonb_cast,
            pay,
            u64::from(plen),
            cx.as_ptr().cast(),
            core::ptr::null_mut(),
        )
    }
    .map(|_| ())
}
sift_pg_base::pg_try_res_fns! {
    pub(crate) rd_begin_try(rd: &SiftF1ReaderOpsC, src: *mut u8, sb_lo: u32, sb_hi: u32, prune: *const SiftSrcPruneC, nprune: c_int) -> () => (rd.begin)(src.cast(), sb_lo, sb_hi, prune, nprune);
    pub(crate) rd_filter_types_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, leaf: c_int, types: u32, bits: &mut RowMask<'_>, known: *mut bool) -> () => { (rd.filter_types)(src.cast(), unit, leaf, types, bits.as_mut_ptr(), known); };
    pub(crate) rd_open_try(rd: &SiftF1ReaderOpsC, heap: *mut HostRel, index: *mut HostRel, snap: *mut sift_abi::HostSnap, cx: *mut HostMemCtx, view: *const c_void) -> *mut c_void => (rd.open)(heap, index, snap, cx, view);
    pub(crate) rd_close_try(rd: &SiftF1ReaderOpsC, src: *mut u8) -> () => (rd.close)(src.cast());
    pub(crate) rd_next_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *mut SiftSrcUnitC) -> bool => (rd.next)(src.cast(), unit);
    pub(crate) rd_zone_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, leaf: c_int, z: *mut SiftSrcZoneC) -> () => { if let Some(zone) = rd.zone { zone(src.cast(), unit, leaf, z); } };
    pub(crate) rd_layout_try(rd: &SiftF1ReaderOpsC, rel: *mut HostRel) -> *const SiftSrcLayoutC => (rd.layout)(rel).cast_const();
    pub(crate) rd_stats_try(rd: &SiftF1ReaderOpsC, rel: *mut HostRel, st_out: *mut SiftSrcStatsC) -> () => (rd.stats)(rel, st_out);
    pub(crate) rd_split_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC) -> () => { if let Some(split) = rd.split { split(src.cast(), unit); } };
    pub(crate) rd_vet_needed_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC) -> bool => (rd.vet_needed)(src.cast(), unit);
    pub(crate) rd_read_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, leaf: c_int, vec: *mut SiftSrcVecC) -> () => (rd.read)(src.cast(), unit, leaf, vec);
    pub(crate) rd_tids_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, ords: *const u32, n: c_int, tids: *mut CItemPointerData) -> () => (rd.tids)(src.cast(), unit, ords, n, tids);
}
#[inline]
pub(crate) unsafe fn rd_view_size(rd: &SiftF1ReaderOpsC, src: *mut u8) -> usize {
    unsafe { (rd.view_size)(src.cast()) }
}
#[inline]
pub(crate) unsafe fn rd_super(rd: &SiftF1ReaderOpsC, src: *mut u8, on: bool) {
    if let Some(f) = rd.super_fn {
        unsafe { f(src.cast(), on) };
    }
}
#[inline]
pub(crate) unsafe fn rd_select(rd: &SiftF1ReaderOpsC, src: *mut u8, keep: *const c_void) {
    unsafe { (rd.select)(src.cast(), keep) };
}
#[inline]
pub(crate) unsafe fn rd_elems(rd: &SiftF1ReaderOpsC, src: *mut u8, elems: *const SiftColPruneC) {
    if let Some(f) = rd.elems {
        unsafe { f(src.cast(), elems) };
    }
}
#[inline]
pub(crate) unsafe fn col_rel_first_att(index: &HostRel, attno: i16) -> c_int {
    unsafe { pg::reader_col_rel(index.as_ptr().cast(), i64::from(attno)) as i64 as c_int }
}
pub(crate) unsafe fn par_morsel_begin_try(s: *mut F1ParScan, view: *const u64, nview: u32) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::fold_begin(s, u64::from(nview), view.cast(), err) })
}
pub(crate) unsafe fn par_morsel_try(
    s: *mut F1ParScan,
    into: *mut SiftAggGroup,
    first: u32,
    n: u32,
) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::fold_range(s, u64::from(first), u64::from(n), into, err) })
}
pub(crate) unsafe fn par_unmatched_try(s: *mut F1ParScan) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::fold_unmatched(s, err) })
}
pub(crate) unsafe fn par_end_try(s: *mut F1ParScan) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::fold_close(s, err) })
}
pub(crate) unsafe fn zone_compile_quals_try(
    heap: &HostRel,
    indexqual: *mut sift_abi::PgList,
    cx: &HostMemCtx,
) -> Result<*mut SiftStoreQuals, SiftError> {
    pg::run(|err| unsafe { pg::raw::parallel_open(cx.as_ptr().cast(), heap.as_ptr(), indexqual, err) })
}
#[inline]
pub(crate) unsafe fn zone_bind_quals(q: *mut SiftStoreQuals, econtext: *mut sift_abi::PgExprContext) {
    unsafe { pg::ecxt_estate(q, econtext) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn zone_fold_run_try(
    spec: *const SiftAggSpec,
    g: *mut SiftAggGroup,
    host: &HostRel,
    is_table: bool,
    quals_list: *mut sift_abi::PgList,
    estate: *mut sift_abi::PgExecutorState,
    stats: *mut SiftAggScanStats,
    star: *mut c_void,
    snap: &sift_abi::HostSnap,
    keys: *const SiftF1ScanC,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut args: [*mut c_void; 11] = [
        spec.cast::<core::ffi::c_void>().cast_mut(),
        g.cast(),
        host.as_ptr().cast(),
        quals_list.cast(),
        estate.cast(),
        stats.cast(),
        star,
        snap.as_ptr().cast(),
        keys.cast::<core::ffi::c_void>().cast_mut(),
        next_chunk.cast_mut(),
        chunk_arg,
    ];
    pg::run(|err| unsafe { pg::raw::parallel_context(args.as_mut_ptr().cast(), is_table, err) })
}
pub(crate) unsafe fn zone_scankey_quals_try(
    index: &HostRel,
    keys: *const sift_pg_base::sys::pg::ScanKeyData,
    nkeys: c_int,
) -> Result<*mut sift_abi::PgList, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_col::fold_driver::sift_srcfold_scankey_quals(index.as_ptr(), keys.cast_mut(), nkeys)
        })
    }
}
#[inline]
pub(crate) unsafe fn zone_table_quals(
    q: *const SiftStoreQuals,
) -> (*mut sift_abi::PgList, *mut sift_abi::PgExecutorState) {
    let c = unsafe { pg::estate(q) };
    (c.1, c.2)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn zone_scan_arms_try(
    cohort: *mut SiftAggFuseCohort,
    arms: *const SiftAggScanArm,
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    keys: *const sift_pg_base::sys::pg::ScanKeyData,
    nkeys: c_int,
    snap: &sift_abi::HostSnap,
    scan: *const SiftF1ScanC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::parallel_scan(
            snap.as_ptr().cast(),
            scan.cast(),
            cohort,
            arms,
            index.map_or(core::ptr::null_mut(), HostRel::as_ptr).cast(),
            heap.map_or(core::ptr::null_mut(), HostRel::as_ptr),
            keys as usize as u64,
            i64::from(nkeys),
        )
    }
}
pub(crate) fn collation_is_det_try(collid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::get_collation_isdeterministic(u64::from(collid)) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn text_datum_slice_try(d: usize) -> Result<(*const c_char, u32), SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::datum_get_text_pp(d as u64, err) })?;
    Ok((c.0.cast(), c.1 as u32))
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
