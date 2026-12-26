//! Live C-ABI cutover for `src/col/f1/reader.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_col_api::format::SIFT_COL_MAX_LANES;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::ffi_guard;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::flip2_f1::store_card::SiftSrcLayoutC;
use crate::r3_f1_ws_ffi::abi::{
    SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, SIFT_SRC_CAL, SIFT_SRC_PAD,
    SIFT_SRCZONE_MAX, SiftAggGranCountsC, SiftCHeadEntC, SiftColVecC, SiftColZoneC, SiftF1IdxC,
    SiftSrcBufC, SiftSrcDictC, SiftSrcHistC, SiftSrcLeafBufC, SiftSrcPresenceC, SiftSrcRollupC,
    SiftSrcRollupNeedC, SiftSrcUnitAggC, SiftSrcUnitC, SiftSrcVecC, SiftSrcWideC, SiftSrcZoneC,
    r3_a_allocset_create, r3_a_col_begin_zones_try, r3_a_col_close_try, r3_a_col_counters,
    r3_a_col_def, r3_a_col_heap_sbs, r3_a_col_lane_n_try, r3_a_col_maint_tick_try,
    r3_a_col_next_try, r3_a_col_open_try, r3_a_col_row_tids_try, r3_a_col_scan_note_try,
    r3_a_col_super, r3_a_col_unit_bridge_may_try, r3_a_col_unit_dict_match_try,
    r3_a_col_unit_except_try, r3_a_col_unit_filter_inline_text_try, r3_a_col_unit_hll_try,
    r3_a_col_unit_keeps_except_try, r3_a_col_unit_lazy_dict, r3_a_col_unit_seg_count_try,
    r3_a_col_unit_seg_elems_try, r3_a_col_unit_seg_range_try, r3_a_col_unit_split_try,
    r3_a_col_view_export_try, r3_a_col_view_size, r3_a_col_zone_try, r3_a_def_value_lanes,
    r3_a_rel_oid, r3_a_srczone_preds_try, r3_a_unit_stored, sift_r3_mcxt_reset,
    sift_r3_mcxt_switch,
};
use crate::r3_f1_ws_ffi::reader_meta::f1_idx_layout_impl;
use crate::r3_f1_ws_ffi::reader_unit::{
    f1_seg_hist_impl, f1_unit_agg_impl, f1_unit_head_impl, f1_unit_hist_impl,
    f1_unit_presence_impl, f1_unit_rollup_impl, f1_unit_rows_impl,
};
use crate::r3_f1_ws_ffi::src_sel::{
    sift_srcsel_init, sift_srcsel_rows_left, srcsel_fill_impl, srcsel_filter_types_impl,
    srcsel_leaf_buf_impl, srcsel_live_impl, srcsel_read_impl, srcsel_read_lane_impl,
    srcsel_unit_impl, srcsel_vet_impl, srcsel_vet_needed_impl,
};
use crate::r3_f1_ws_ffi::src_wide::srcwide_build_impl;
use crate::r3_f1_ws_ffi::{pg_alloc, pg_realloc};

#[inline]
unsafe fn idx_is_wide(r: &SiftF1IdxC, leaf: c_int) -> bool {
    let idx = leaf as usize;
    // SAFETY: `r.lay.leaf` and `r.raw` have `nleaves` entries.
    unsafe { (*(*r.lay).leaf.add(idx)).wide && !*r.raw.add(idx) }
}

/// Direct infallible C-ABI export of `sift_f1_idx_colsource`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_idx_colsource(impl_ptr: *mut c_void) -> *mut c_void {
    // SAFETY: `impl_ptr` is a valid `SiftF1IdxC*`.
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).cs }
}

/// Direct infallible C-ABI export of `sift_f1_units_pruned`.
///
/// # Safety
/// `src` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_units_pruned(src: *const c_void, out: *mut SiftAggGranCountsC) {
    // SAFETY: `r3_a_col_counters` returns a valid `SiftColCountersC*`.
    let c = unsafe { &*r3_a_col_counters(src) };
    // SAFETY: `out` is valid writable memory.
    let o = unsafe { &mut *out };
    o.pruned_zone += c.units_pruned - c.units_set;
    o.pruned_skip += c.units_set;
    o.point_rows += c.point_rows;
    o.vetted += c.rows_vetted - c.rows_log;
    o.log_vetted += c.rows_log;
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.source_layout`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_source_layout(
    impl_ptr: *const c_void,
) -> *const SiftSrcLayoutC {
    // SAFETY: `impl_ptr` is a valid `SiftF1IdxC*`.
    unsafe { (*(impl_ptr as *const SiftF1IdxC)).lay }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.view_size`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_view_size(impl_ptr: *mut c_void) -> usize {
    // SAFETY: `impl_ptr` is valid.
    unsafe { r3_a_col_view_size((*(impl_ptr as *mut SiftF1IdxC)).cs) }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.nsb`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_nsb(impl_ptr: *mut c_void) -> u32 {
    // SAFETY: `impl_ptr` is valid.
    unsafe { r3_a_col_heap_sbs((*(impl_ptr as *mut SiftF1IdxC)).cs) }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.select`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_select(impl_ptr: *mut c_void, keep: *const c_void) {
    // SAFETY: `impl_ptr` is valid.
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).sel.keep = keep };
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.elems`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_elems(impl_ptr: *mut c_void, z: *const SiftColPruneC) {
    // SAFETY: `impl_ptr` is valid.
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).elems = z };
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.pruned`.
///
/// # Safety
/// `impl_ptr` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_pruned(
    impl_ptr: *mut c_void,
    out: *mut SiftAggGranCountsC,
) {
    // SAFETY: `impl_ptr` and `out` are valid.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        sift_f1_units_pruned(r.cs, out);
        (*out).pruned_zone = (*out).pruned_zone.wrapping_add(r.sel.units_skipped as u64);
    }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.super`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_super(impl_ptr: *mut c_void, on: bool) {
    // SAFETY: `impl_ptr` is valid.
    unsafe { r3_a_col_super((*(impl_ptr as *mut SiftF1IdxC)).cs, on) };
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.unit_seg`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_seg(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
) -> *const c_void {
    let mut seg = ptr::null_mut();
    let mut u = 0u32;
    // SAFETY: `impl_ptr` is valid.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r3_a_unit_stored(&r.unit, &mut seg, &mut u) {
            seg
        } else {
            ptr::null()
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_idx_open_keys_impl(
    heap: *mut c_void,
    index: *mut c_void,
    snapshot: *mut c_void,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `mcxt` is a valid PG MemoryContext.
    let r = unsafe { pg_alloc(mcxt, size_of::<SiftF1IdxC>(), 8, true)? } as *mut SiftF1IdxC;
    // SAFETY: switches into `mcxt` and always restores `old`.
    let old = unsafe { sift_r3_mcxt_switch(mcxt) };
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `r` was just allocated.
        let rref = unsafe { &mut *r };
        rref.cxt = mcxt;
        rref.heap = heap;
        rref.index = index;
        rref.snapshot = snapshot;
        let flags = SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS;
        crate::guard::host_try(|eb| {
            // SAFETY: `heap`, `index`, `snapshot`, `mcxt`, `rref.cs`, `eb` are valid.
            unsafe {
                r3_a_col_open_try(
                    heap,
                    index,
                    snapshot,
                    mcxt,
                    flags,
                    view,
                    keys,
                    &mut rref.cs,
                    eb,
                )
            }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: `index`, `rref.cs`, `eb` are valid.
            unsafe { r3_a_col_scan_note_try(index, rref.cs, eb) }
        })?;
        // SAFETY: `index` is valid.
        let lay = unsafe { f1_idx_layout_impl(index)? };
        rref.lay = lay;
        // SAFETY: `lay` is non-null.
        let nleaves = (unsafe { (*lay).nleaves }).max(1) as usize;
        unsafe fn alloc_leaf_array<T>(nleaves: usize) -> Result<*mut T, SiftError> {
            // SAFETY: allocates zeroed `nleaves` elements in current PG memory context.
            Ok(unsafe { pg_alloc(ptr::null_mut(), nleaves * size_of::<T>(), 8, true)? }.cast())
        }
        // SAFETY: `mcxt` is current context.
        unsafe {
            rref.dict = alloc_leaf_array::<SiftSrcDictC>(nleaves)?;
            rref.buf = alloc_leaf_array::<SiftSrcLeafBufC>(nleaves)?;
            rref.raw = alloc_leaf_array::<bool>(nleaves)?;
            rref.wide = alloc_leaf_array::<SiftSrcWideC>(nleaves)?;
            rref.wgen = alloc_leaf_array::<u64>(nleaves)?;
            rref.ugen = 1;
            sift_srcsel_init(&mut rref.sel, mcxt, r3_a_rel_oid(heap));
        }
        Ok(())
    })();
    // SAFETY: restores previous MemoryContext.
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    Ok(r.cast())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_idx_open_keys(
    heap: *mut c_void,
    index: *mut c_void,
    snapshot: *mut c_void,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let p = unsafe { f1_idx_open_keys_impl(heap, index, snapshot, mcxt, view, keys)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_view_export(
    impl_ptr: *mut c_void,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `buf` are valid.
        host_try(|eb| unsafe {
            r3_a_col_view_export_try((*(impl_ptr as *mut SiftF1IdxC)).cs, buf, eb)
        })
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_close(
    impl_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        // SAFETY: `r.cs` is valid.
        let dirty_rows = unsafe { (*r3_a_col_counters(r.cs)).dirty_rows };
        // SAFETY: `r.index` is valid.
        let indexoid = unsafe { r3_a_rel_oid(r.index) };
        crate::guard::host_try(|eb| {
            // SAFETY: `r.cs` is valid.
            unsafe { r3_a_col_close_try(r.cs, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: `indexoid` is valid.
            unsafe { r3_a_col_maint_tick_try(indexoid, dirty_rows, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_begin(
    impl_ptr: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        // SAFETY: zero-init predicate array.
        let mut preds: [SiftColPredC; SIFT_SRCZONE_MAX] = unsafe { core::mem::zeroed() };
        let mut n: c_int = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: `r.zones`, `r.cxt`, `prune`, `preds`, `n`, `eb` are valid.
            unsafe {
                r3_a_srczone_preds_try(
                    &mut r.zones,
                    r.cxt,
                    prune,
                    nprune,
                    preds.as_mut_ptr(),
                    &mut n,
                    eb,
                )
            }
        })?;
        if r.elems.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: `r.cs`, `preds`, `r.zones.zone`, `eb` are valid.
                unsafe {
                    r3_a_col_begin_zones_try(
                        r.cs,
                        preds.as_ptr(),
                        n,
                        r.zones.zone,
                        r.zones.nzone,
                        sb_lo,
                        sb_hi,
                        eb,
                    )
                }
            })?;
            return Ok(());
        }
        let need = r.zones.nzone + 1;
        if need > r.nzbuf {
            r.nzbuf = need;
            let bytes = (r.nzbuf as usize) * size_of::<SiftColPruneC>();
            // SAFETY: allocates/reallocates `r.zbuf` in `r.cxt`.
            r.zbuf = if r.zbuf.is_null() {
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                unsafe { pg_alloc(r.cxt, bytes, 8, false)? }.cast()
            } else {
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                unsafe { pg_realloc(r.zbuf.cast(), bytes)? }.cast()
            };
        }
        let nz = r.zones.nzone as usize;
        // SAFETY: `r.zbuf` holds at least `nz + 1` entries.
        unsafe {
            if nz > 0 {
                ptr::copy_nonoverlapping(r.zones.zone, r.zbuf, nz);
            }
            *r.zbuf.add(nz) = *r.elems;
            host_try(|eb| {
                r3_a_col_begin_zones_try(
                    r.cs,
                    preds.as_ptr(),
                    n,
                    r.zbuf,
                    r.zones.nzone + 1,
                    sb_lo,
                    sb_hi,
                    eb,
                )
            })?;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_next(
    impl_ptr: *mut c_void,
    unit: *mut SiftSrcUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `unit` are valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        r.sel.compact = false;
        let nrow: u32 = loop {
            let mut got = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `r.cs`, `r.unit`, `got`, `eb` are valid.
                unsafe { r3_a_col_next_try(r.cs, &mut r.unit, &mut got, eb) }
            })?;
            if !got {
                // SAFETY: `out` is valid.
                unsafe { *out = false };
                return Ok(());
            }
            r.ugen += 1;
            let mut nr = r.unit.nrows;
            if r.sel.keep.is_null() {
                break nr;
            }
            // SAFETY: `r.sel`, `r.unit`, `nr` are valid.
            if unsafe { srcsel_unit_impl(&mut r.sel, &r.unit, &mut nr)? } {
                break nr;
            }
        };
        // SAFETY: `unit` and `out` are valid.
        unsafe {
            (*unit).sb = r.unit.sb;
            (*unit).nrow = nrow as c_int;
            (*unit).nsu = r.unit.nsu;
            (*unit).priv_ptr = impl_ptr;
            *out = true;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_live(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `bits` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        // SAFETY: `r.sel`, `r.unit`, `bits` are valid.
        unsafe { srcsel_live_impl(&r.sel, &r.unit, bits) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_vet(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `bits` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        // SAFETY: `r.sel`, `r.cs`, `r.unit`, `bits` are valid.
        unsafe { srcsel_vet_impl(&r.sel, r.cs, &r.unit, bits) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_vet_needed(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `out` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        // SAFETY: `r.unit` is valid.
        let need = unsafe { srcsel_vet_needed_impl(&r.unit)? };
        // SAFETY: `out` is valid.
        unsafe { *out = need };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_tids(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    rows: *const u32,
    n: c_int,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr`, `rows`, `tids` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        let cnt = n.max(0) as usize;
        if r.sel.compact {
            let mut ords = vec![0u32; cnt.max(1)];
            for (i, slot) in ords.iter_mut().take(cnt).enumerate() {
                // SAFETY: `rows[i]` indexes `r.sel.idx`.
                unsafe {
                    let row = *rows.add(i) as usize;
                    *slot = *r.sel.idx.add(row);
                }
            }
            // SAFETY: `r.unit`, `ords`, `tids`, `eb` are valid.
            host_try(|eb| unsafe {
                r3_a_col_row_tids_try(&r.unit, ords.as_ptr(), cnt as u32, tids, eb)
            })?;
        } else {
            crate::guard::host_try(|eb| {
                // SAFETY: `r.unit`, `rows`, `tids`, `eb` are valid.
                unsafe { r3_a_col_row_tids_try(&r.unit, rows, cnt as u32, tids, eb) }
            })?;
        }
        Ok(())
    })
}

unsafe fn wide_unit(r: &mut SiftF1IdxC, leaf: c_int) -> Result<*const SiftSrcWideC, SiftError> {
    let idx = leaf as usize;
    // SAFETY: `r.wide` and `r.wgen` have `nleaves` entries.
    let w = unsafe { &mut *r.wide.add(idx) };
    // SAFETY: `r.wgen[idx]` is valid.
    if unsafe { *r.wgen.add(idx) } != r.ugen {
        // SAFETY: `r.cs` is valid.
        let def = unsafe { r3_a_col_def(r.cs, leaf) };
        // SAFETY: `def` is valid.
        let nlanes = unsafe { r3_a_def_value_lanes(def) } as usize;
        // SAFETY: zero-init `SiftColVecC` array.
        let mut v: [SiftColVecC; SIFT_COL_MAX_LANES as usize] = unsafe { core::mem::zeroed() };
        for (k, vk) in v.iter_mut().take(nlanes).enumerate() {
            // SAFETY: `r.sel`, `r.unit`, `vk` are valid.
            unsafe { srcsel_read_impl(&r.sel, &r.unit, leaf + (k as c_int), vk)? };
        }
        w.cxt = r.cxt;
        // SAFETY: `w`, `def`, `v` are valid.
        unsafe { srcwide_build_impl(w, &*def, v.as_ptr(), v[0].n)? };
        r.wseq += 1;
        // SAFETY: `r.dict` and `r.wgen` have `nleaves` entries.
        unsafe {
            *r.dict.add(idx) = SiftSrcDictC {
                id: (0x7000_0000_0000_0000u64 + r.wseq) as usize as *const c_void,
                n: w.nd,
                off: w.off,
                bytes: w.bytes,
                order: None,
                octx: ptr::null(),
                get: None,
                full: None,
                gctx: ptr::null(),
            };
            *r.wgen.add(idx) = r.ugen;
        }
    }
    Ok(w as *const SiftSrcWideC)
}

pub(crate) mod ops;
pub use ops::*;
