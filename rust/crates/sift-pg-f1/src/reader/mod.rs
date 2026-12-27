//! Live C-ABI cutover for `src/col/f1/reader.c`.

use crate::common::host_out;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_col_api::format::SIFT_COL_MAX_LANES;
use sift_pg_base::host_result;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::abi::ws::{
    SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, SIFT_SRC_CAL, SIFT_SRC_PAD,
    SIFT_SRCZONE_MAX, SiftAggGranCountsC, SiftCHeadEntC, SiftColVecC, SiftColZoneC, SiftF1IdxC,
    SiftSrcBufC, SiftSrcDictC, SiftSrcHistC, SiftSrcLeafBufC, SiftSrcPresenceC, SiftSrcRollupC,
    SiftSrcRollupNeedC, SiftSrcUnitAggC, SiftSrcUnitC, SiftSrcVecC, SiftSrcWideC, SiftSrcZoneC,
    allocset_create, col_maint_tick_try, col_scan_note_try, col_unit_bridge_may_try,
    col_unit_split_try, col_view_export_try, def_value_lanes, sift_col_heap_sbs, sift_col_super,
    sift_col_unit_lazy_dict, sift_col_unit_stored, sift_col_view_size, sift_r3_mcxt_reset,
    sift_r3_mcxt_switch, sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_lane_n,
    sift_rs_col_next, sift_rs_col_open, sift_rs_col_row_tids, sift_rs_col_unit_dict_match,
    sift_rs_col_unit_except, sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_hll,
    sift_rs_col_unit_keeps_except, sift_rs_col_unit_seg_count, sift_rs_col_unit_seg_elems,
    sift_rs_col_unit_seg_range, sift_rs_col_zone, srczone_preds_try,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::pg_realloc;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::SiftSrcLayoutC;
use crate::reader::meta::f1_idx_layout_impl;
use crate::reader::unit::{
    f1_seg_hist_impl, f1_unit_agg_impl, f1_unit_head_impl, f1_unit_hist_impl,
    f1_unit_presence_impl, f1_unit_rollup_impl, f1_unit_rows_impl,
};
use crate::store_run::sel::sift_srcsel_init;
use crate::store_run::sel::sift_srcsel_rows_left;
use crate::store_run::sel::srcsel_fill_impl;
use crate::store_run::sel::srcsel_filter_types_impl;
use crate::store_run::sel::srcsel_leaf_buf_impl;
use crate::store_run::sel::srcsel_live_impl;
use crate::store_run::sel::srcsel_read_impl;
use crate::store_run::sel::srcsel_read_lane_impl;
use crate::store_run::sel::srcsel_unit_impl;
use crate::store_run::sel::srcsel_vet_impl;
use crate::store_run::sel::srcsel_vet_needed_impl;
use crate::store_run::wide::srcwide_build_impl;
use crate::table::col::dict::SiftColValueC;

#[inline]
fn idx_is_wide(r: &SiftF1IdxC, leaf: c_int) -> bool {
    let idx = leaf as usize;
    // SAFETY: `r.lay.leaf` and `r.raw` have `nleaves` entries.
    unsafe { (*(*r.lay).leaf.add(idx)).wide && !*r.raw.add(idx) }
}

/// Direct infallible C-ABI export of `sift_f1_idx_colsource`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_idx_colsource(
    impl_ptr: *mut c_void,
) -> *mut crate::abi::src::SiftColSourceC {
    // SAFETY: `impl_ptr` is a valid `SiftF1IdxC*`.
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).cs }
}

/// Direct infallible C-ABI export of `sift_f1_units_pruned`.
///
/// # Safety
/// `src` and `out` must be valid pointers.
pub unsafe fn sift_f1_units_pruned(
    src: *const crate::abi::src::SiftColSourceC,
    out: *mut SiftAggGranCountsC,
) {
    // SAFETY: `col_counters` returns a valid `SiftColCountersC*`.
    // SAFETY: `out` is valid writable memory.
    let (c, o) = unsafe {
        (
            &*crate::scan::source::ops::sift_col_counters(src.cast()),
            &mut *out,
        )
    };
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
pub(crate) unsafe extern "C" fn sift_rs_f1_idx_source_layout(
    impl_ptr: *const c_void,
) -> *const SiftSrcLayoutC {
    // SAFETY: `impl_ptr` is a valid `SiftF1IdxC*`.
    unsafe { (*(impl_ptr as *const SiftF1IdxC)).lay }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.view_size`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
pub unsafe extern "C" fn sift_rs_f1_idx_view_size(impl_ptr: *mut c_void) -> usize {
    // SAFETY: `impl_ptr` is valid.
    unsafe { sift_col_view_size((*(impl_ptr as *mut SiftF1IdxC)).cs) }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.nsb`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
pub unsafe extern "C" fn sift_rs_f1_idx_nsb(impl_ptr: *mut c_void) -> u32 {
    // SAFETY: `impl_ptr` is valid.
    unsafe { sift_col_heap_sbs((*(impl_ptr as *mut SiftF1IdxC)).cs) }
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.select`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
pub unsafe extern "C" fn sift_rs_f1_idx_select(impl_ptr: *mut c_void, keep: *const c_void) {
    // SAFETY: `impl_ptr` is valid.
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).sel.keep = keep };
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.elems`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
pub unsafe extern "C" fn sift_rs_f1_idx_elems(impl_ptr: *mut c_void, z: *const SiftColPruneC) {
    // SAFETY: `impl_ptr` is valid.
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).elems = z };
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.pruned`.
///
/// # Safety
/// `impl_ptr` and `out` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_f1_idx_pruned(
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
pub unsafe extern "C" fn sift_rs_f1_idx_super(impl_ptr: *mut c_void, on: bool) {
    // SAFETY: `impl_ptr` is valid.
    unsafe { sift_col_super((*(impl_ptr as *mut SiftF1IdxC)).cs, on) };
}

/// Direct infallible C-ABI export for `SiftF1ReaderOps.unit_seg`.
///
/// # Safety
/// `impl_ptr` must be a valid `SiftF1Idx*`.
pub(crate) unsafe extern "C" fn sift_rs_f1_idx_unit_seg(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
) -> *const sift_pg_col::host::types::SiftColSegmentC {
    let mut seg = ptr::null_mut();
    let mut u = 0u32;
    // SAFETY: `impl_ptr` is valid.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if sift_col_unit_stored(&r.unit, &mut seg, &mut u) {
            seg
        } else {
            ptr::null()
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1_idx_open_keys_impl(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = pg_alloc(mcxt, size_of::<SiftF1IdxC>(), 8, true)? as *mut SiftF1IdxC;
        let old = sift_r3_mcxt_switch(mcxt);
        let res = (|| -> Result<(), SiftError> {
            let rref = &mut *r;
            rref.cxt = mcxt;
            rref.heap = heap;
            rref.index = index;
            rref.snapshot = snapshot;
            let flags = SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS;

            host_result!(sift_rs_col_open(
                heap,
                index,
                snapshot,
                mcxt,
                flags,
                view,
                keys,
                (&raw mut rref.cs).cast()
            ))?;
            host_result!(col_scan_note_try(index, rref.cs))?;
            let lay = f1_idx_layout_impl(index)?;
            rref.lay = lay;
            let nleaves = ((*lay).nleaves).max(1) as usize;
            unsafe fn alloc_leaf_array<T>(nleaves: usize) -> Result<*mut T, SiftError> {
                // SAFETY: allocates zeroed `nleaves` elements in current PG memory context.
                Ok(unsafe { pg_alloc(ptr::null_mut(), nleaves * size_of::<T>(), 8, true)? }.cast())
            }

            rref.dict = alloc_leaf_array::<SiftSrcDictC>(nleaves)?;
            rref.buf = alloc_leaf_array::<SiftSrcLeafBufC>(nleaves)?;
            rref.raw = alloc_leaf_array::<bool>(nleaves)?;
            rref.wide = alloc_leaf_array::<SiftSrcWideC>(nleaves)?;
            rref.wgen = alloc_leaf_array::<u64>(nleaves)?;
            rref.ugen = 1;
            sift_srcsel_init(
                &mut rref.sel,
                mcxt,
                crate::col::pg_prim::sift_cpg_rel_oid(heap),
            );

            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res?;
        Ok(r.cast())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_idx_open_keys(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
    out: *mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let p = unsafe { f1_idx_open_keys_impl(heap, index, snapshot, mcxt, view, keys)? };
    // SAFETY: `out` is valid.
    unsafe { *out = p };
    Ok(())
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_f1_idx_view_export(
    impl_ptr: *mut c_void,
    buf: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `impl_ptr` and `buf` are valid.
    {
        unsafe { col_view_export_try((*(impl_ptr as *mut SiftF1IdxC)).cs, buf) };
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_f1_idx_close(impl_ptr: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let dirty_rows = (*crate::scan::source::ops::sift_col_counters(r.cs.cast())).dirty_rows;
        let indexoid = crate::col::pg_prim::sift_cpg_rel_oid(r.index);
        host_result!(sift_rs_col_close(r.cs.cast()))?;
        col_maint_tick_try(indexoid, dirty_rows as i64)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_begin(
    impl_ptr: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let mut preds: [SiftColPredC; SIFT_SRCZONE_MAX] = core::mem::zeroed();
        let n = srczone_preds_try(&mut r.zones, r.cxt, prune, nprune, preds.as_mut_ptr())?;
        if r.elems.is_null() {
            host_result!(sift_rs_col_begin_zones(
                r.cs.cast(),
                preds.as_ptr(),
                n,
                r.zones.zone,
                r.zones.nzone,
                sb_lo,
                sb_hi
            ))?;
            return Ok(());
        }
        let need = r.zones.nzone + 1;
        if need > r.nzbuf {
            r.nzbuf = need;
            let bytes = (r.nzbuf as usize) * size_of::<SiftColPruneC>();
            r.zbuf = if r.zbuf.is_null() {
                pg_alloc(r.cxt, bytes, 8, false)?.cast()
            } else {
                pg_realloc(r.zbuf.cast(), bytes)?.cast()
            };
        }
        let nz = r.zones.nzone as usize;

        if nz > 0 {
            ptr::copy_nonoverlapping(r.zones.zone, r.zbuf, nz);
        }
        *r.zbuf.add(nz) = *r.elems;
        host_result!(sift_rs_col_begin_zones(
            r.cs.cast(),
            preds.as_ptr(),
            n,
            r.zbuf,
            r.zones.nzone + 1,
            sb_lo,
            sb_hi
        ))?;

        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_next(
    impl_ptr: *mut c_void,
    unit: *mut SiftSrcUnitC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        r.sel.compact = false;
        let nrow: u32 = loop {
            let got = host_out(false, |output, err| {
                sift_rs_col_next(r.cs.cast(), &mut r.unit, output, err)
            })?;
            if !got {
                *out = false;
                return Ok(());
            }
            r.ugen += 1;
            let mut nr = r.unit.nrows;
            if r.sel.keep.is_null() {
                break nr;
            }
            if srcsel_unit_impl(&mut r.sel, &r.unit, &mut nr)? {
                break nr;
            }
        };

        (*unit).sb = r.unit.sb;
        (*unit).nrow = nrow as c_int;
        (*unit).nsu = r.unit.nsu;
        (*unit).priv_ptr = impl_ptr;
        *out = true;

        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_live(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: `impl_ptr` and `bits` are valid.
    let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
    // SAFETY: `r.sel`, `r.unit`, `bits` are valid.
    unsafe { srcsel_live_impl(&r.sel, &r.unit, bits) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_vet(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    bits: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: `impl_ptr` and `bits` are valid.
    let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
    // SAFETY: `r.sel`, `r.cs`, `r.unit`, `bits` are valid.
    unsafe { srcsel_vet_impl(&r.sel, r.cs, &r.unit, bits) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_vet_needed(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let need = srcsel_vet_needed_impl(&r.unit)?;
        *out = need;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_tids(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    rows: *const u32,
    n: c_int,
    tids: *mut CItemPointerData,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let cnt = n.max(0) as usize;
        if r.sel.compact {
            let mut ords = vec![0u32; cnt.max(1)];
            for (i, slot) in ords.iter_mut().take(cnt).enumerate() {
                let row = *rows.add(i) as usize;
                *slot = *r.sel.idx.add(row);
            }

            sift_pg_base::host_result!(sift_rs_col_row_tids(
                &r.unit,
                ords.as_ptr(),
                cnt as u32,
                tids
            ))?;
        } else {
            host_result!(sift_rs_col_row_tids(&r.unit, rows, cnt as u32, tids))?;
        }
        Ok(())
    }
}

fn wide_unit(r: &mut SiftF1IdxC, leaf: c_int) -> Result<*const SiftSrcWideC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let idx = leaf as usize;
        let w = &mut *r.wide.add(idx);
        if *r.wgen.add(idx) != r.ugen {
            let def = crate::scan::source::ops::sift_col_def(r.cs.cast(), leaf);
            let nlanes = def_value_lanes(def) as usize;
            let mut v: [SiftColVecC; SIFT_COL_MAX_LANES as usize] = core::mem::zeroed();
            for (k, vk) in v.iter_mut().take(nlanes).enumerate() {
                srcsel_read_impl(&r.sel, &r.unit, leaf + (k as c_int), vk)?;
            }
            w.cxt = r.cxt;
            srcwide_build_impl(w, &*def, v.as_ptr(), v[0].n)?;
            r.wseq += 1;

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
        Ok(w as *const SiftSrcWideC)
    }
}

pub(crate) mod ops;

pub mod meta;
pub mod unit;
