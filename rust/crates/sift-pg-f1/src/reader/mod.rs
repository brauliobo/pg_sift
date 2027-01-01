use crate::abi::ws::{
    SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, SIFT_SRC_CAL, SIFT_SRC_PAD, SIFT_SRCZONE_MAX,
    SiftAggGranCountsC, SiftCHeadEntC, SiftColVecC, SiftColZoneC, SiftF1IdxC, SiftRsColBeginZonesArgs,
    SiftRsColOpenArgs, SiftSrcBufC, SiftSrcDictC, SiftSrcHistC, SiftSrcPresenceC, SiftSrcRollupC, SiftSrcRollupNeedC,
    SiftSrcUnitAggC, SiftSrcUnitC, SiftSrcVecC, SiftSrcWideC, SiftSrcZoneC, allocset_create, col_maint_tick_try,
    col_scan_note_try, def_value_lanes, sift_col_heap_sbs, sift_col_super, sift_col_unit_lazy_dict,
    sift_col_unit_stored, sift_col_view_size, sift_r3_mcxt_reset, sift_rs_col_begin_zones, sift_rs_col_close,
    sift_rs_col_lane_n, sift_rs_col_next, sift_rs_col_open, sift_rs_col_row_tids, sift_rs_col_unit_except,
    sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_keeps_except, sift_rs_col_unit_seg_count,
    sift_rs_col_unit_seg_elems, sift_rs_col_zone, srczone_preds_try,
};
use crate::common::alloc_zero_in_typed;
use crate::common::host_out;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::pg_realloc;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::core::store_card::SiftSrcLayoutC;
use crate::reader::meta::f1_idx_layout_impl;
use crate::reader::unit::{
    f1_seg_hist_impl, f1_unit_agg_impl, f1_unit_head_impl, f1_unit_hist_impl, f1_unit_presence_impl,
    f1_unit_rollup_impl, f1_unit_rows_impl,
};
use crate::store_run::sel::{
    sift_srcsel_init, sift_srcsel_rows_left, srcsel_fill_impl, srcsel_filter_types_impl, srcsel_leaf_buf_impl,
    srcsel_ords, srcsel_read_impl, srcsel_read_lane_impl, srcsel_unit_impl, srcsel_vet_needed_impl,
};
use crate::store_run::wide::srcwide_build_impl;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_col_api::format::SIFT_COL_MAX_LANES;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
#[inline]
fn idx_is_wide(r: &SiftF1IdxC, leaf: c_int) -> bool {
    let idx = leaf as usize;
    unsafe { (*(*r.lay).leaf.add(idx)).wide && !*r.raw.add(idx) }
}
pub unsafe extern "C" fn sift_f1_idx_colsource(impl_ptr: *mut c_void) -> *mut crate::abi::src::SiftColSourceC {
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).cs }
}
pub fn sift_f1_units_pruned(src: &crate::abi::src::SiftColSourceC, o: &mut SiftAggGranCountsC) {
    let c = &src.cnt;
    o.pruned_zone += c.units_pruned - c.units_set;
    o.pruned_skip += c.units_set;
    o.point_rows += c.point_rows;
    o.vetted += c.rows_vetted - c.rows_log;
    o.log_vetted += c.rows_log;
}
pub(crate) unsafe extern "C" fn sift_rs_f1_idx_source_layout(impl_ptr: *const c_void) -> *const SiftSrcLayoutC {
    unsafe { (*(impl_ptr as *const SiftF1IdxC)).lay }
}
pub unsafe extern "C" fn sift_rs_f1_idx_view_size(impl_ptr: *mut c_void) -> usize {
    unsafe { sift_col_view_size(&*(*(impl_ptr as *mut SiftF1IdxC)).cs) }
}
pub unsafe extern "C" fn sift_rs_f1_idx_nsb(impl_ptr: *mut c_void) -> u32 {
    unsafe { sift_col_heap_sbs(&*(*(impl_ptr as *mut SiftF1IdxC)).cs) }
}
pub unsafe extern "C" fn sift_rs_f1_idx_select(impl_ptr: *mut c_void, keep: *const c_void) {
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).sel.keep = keep };
}
pub unsafe extern "C" fn sift_rs_f1_idx_elems(impl_ptr: *mut c_void, z: *const SiftColPruneC) {
    unsafe { (*(impl_ptr as *mut SiftF1IdxC)).elems = z };
}
pub(crate) unsafe extern "C" fn sift_rs_f1_idx_pruned(impl_ptr: *mut c_void, out: *mut SiftAggGranCountsC) {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        sift_f1_units_pruned(&*r.cs, &mut *out);
        (*out).pruned_zone = (*out).pruned_zone.wrapping_add(r.sel.units_skipped as u64);
    }
}
pub unsafe extern "C" fn sift_rs_f1_idx_super(impl_ptr: *mut c_void, on: bool) {
    unsafe { sift_col_super(&mut *(*(impl_ptr as *mut SiftF1IdxC)).cs, on) };
}
pub(crate) unsafe extern "C" fn sift_rs_f1_idx_unit_seg(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
) -> *const sift_pg_col::host::types::SiftColSegmentC {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        sift_col_unit_stored(&r.unit).map_or(ptr::null(), |(s, _)| s)
    }
}
/// # Safety
/// The open relations and optional snapshot must remain valid until the reader is closed.
/// The view, if present, includes the directory following its header.
pub(crate) unsafe fn f1_idx_open_keys_impl<'cx>(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    snapshot: Option<&sift_abi::HostSnap>,
    cx: McxtRef<'cx>,
    view: Option<PgRef<'_, crate::scan::view_mem::ColViewHdrC>>,
    keys: Option<&SiftKeyRangeC>,
) -> Result<&'cx mut SiftF1IdxC, SiftError> {
    unsafe {
        let mcxt = cx.as_ptr();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let r = &mut *alloc_zero_in_typed::<SiftF1IdxC>(mcxt, 1)?;
        r.cxt = mcxt;
        r.heap = heap.as_ptr();
        r.index = index.as_ptr();
        r.snapshot = snapshot.map_or(ptr::null_mut(), |s| s.as_ptr());
        sift_pg_base::guard::call_host(|err| {
            sift_rs_col_open(SiftRsColOpenArgs {
                heap,
                index,
                snapshot: r.snapshot,
                mcxt,
                flags: SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS,
                view: view.map_or(ptr::null(), |v| v.as_ptr().cast()),
                keys: keys.map_or(ptr::null(), ptr::from_ref),
                out: (&raw mut r.cs).cast(),
                err,
            })
        })?;
        col_scan_note_try(index, &mut *r.cs)?;
        r.lay = f1_idx_layout_impl(index)?.as_ptr();
        let n = (*r.lay).nleaves.max(1) as usize;
        r.dict = alloc_zero_in_typed(mcxt, n)?;
        r.buf = alloc_zero_in_typed(mcxt, n)?;
        r.raw = alloc_zero_in_typed(mcxt, n)?;
        r.wide = alloc_zero_in_typed(mcxt, n)?;
        r.wgen = alloc_zero_in_typed(mcxt, n)?;
        r.ugen = 1;
        sift_srcsel_init(&mut r.sel, cx, heap.oid());
        Ok(r)
    }
}
pub unsafe fn sift_rs_f1_idx_close(r: &mut SiftF1IdxC) -> Result<(), SiftError> {
    unsafe {
        let dirty_rows = (*crate::scan::source::ops::sift_col_counters(r.cs.cast())).dirty_rows;
        let indexoid = (*r.index).oid();
        host_result!(sift_rs_col_close(r.cs.cast()))?;
        col_maint_tick_try(indexoid, dirty_rows as i64)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_begin(
    r: &mut SiftF1IdxC,
    sb_lo: u32,
    sb_hi: u32,
    prune: &[SiftSrcPruneC],
) -> Result<(), SiftError> {
    unsafe {
        let mut preds: [SiftColPredC; SIFT_SRCZONE_MAX] = FromZeros::new_zeroed();
        let n = srczone_preds_try(
            &mut r.zones,
            sift_pg_base::pg::context(r.cxt),
            prune.as_ptr(),
            prune.len() as c_int,
            preds.as_mut_ptr(),
        )?;
        if r.elems.is_null() {
            sift_pg_base::guard::call_host(|__err| {
                sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                    src: &mut *r.cs,
                    preds: preds.as_ptr(),
                    npreds: n,
                    zones: r.zones.zone,
                    nzones: r.zones.nzone,
                    sb_lo,
                    sb_hi,
                    err: __err,
                })
            })?;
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
            sift_pg_base::guard::copy_opt(r.zones.zone, r.zbuf, nz);
        }
        *r.zbuf.add(nz) = *r.elems;
        sift_pg_base::guard::call_host(|__err| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src: &mut *r.cs,
                preds: preds.as_ptr(),
                npreds: n,
                zones: r.zbuf,
                nzones: r.zones.nzone + 1,
                sb_lo,
                sb_hi,
                err: __err,
            })
        })?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_next(
    r: &mut SiftF1IdxC,
    unit: &mut core::mem::MaybeUninit<SiftSrcUnitC>,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        r.sel.compact = false;
        let nrow: u32 = loop {
            let got = host_out(false, |output, err| sift_rs_col_next(r.cs.cast(), &mut r.unit, output, err))?;
            if !got {
                *out = false;
                return Ok(());
            }
            r.ugen += 1;
            let nr = r.unit.nrows;
            if r.sel.keep.is_null() {
                break nr;
            }
            if let Some(nr) = srcsel_unit_impl(&mut r.sel, &r.unit)? {
                break nr;
            }
        };
        unit.write(SiftSrcUnitC {
            sb: r.unit.sb,
            nrow: nrow as i32,
            nsu: r.unit.nsu,
            priv_ptr: ptr::from_mut(r).cast(),
        });
        *out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_vet_needed(r: &SiftF1IdxC, out: &mut bool) -> Result<(), SiftError> {
    unsafe {
        let need = srcsel_vet_needed_impl(&r.unit)?;
        *out = need;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_tids(
    r: &SiftF1IdxC,
    rows: &[u32],
    tids: &mut [core::mem::MaybeUninit<CItemPointerData>],
) -> Result<(), SiftError> {
    let ords;
    let rows = if r.sel.compact {
        ords = unsafe { srcsel_ords(&r.sel, rows)? };
        &ords[..]
    } else {
        rows
    };
    for (dst, tid) in tids.iter_mut().zip(unsafe { sift_rs_col_row_tids(&r.unit, rows)? }) {
        dst.write(tid);
    }
    Ok(())
}
fn wide_unit(r: &mut SiftF1IdxC, leaf: c_int) -> Result<&SiftSrcWideC, SiftError> {
    unsafe {
        let idx = leaf as usize;
        let w = &mut *r.wide.add(idx);
        if *r.wgen.add(idx) != r.ugen {
            let def = crate::scan::source::ops::sift_col_def(r.cs.cast(), leaf);
            let nlanes = def_value_lanes(&*def) as usize;
            let mut v: [SiftColVecC; SIFT_COL_MAX_LANES as usize] = FromZeros::new_zeroed();
            for (k, vk) in v.iter_mut().take(nlanes).enumerate() {
                srcsel_read_impl(&r.sel, &r.unit, leaf + (k as i32), vk)?;
            }
            w.cxt = r.cxt;
            srcwide_build_impl(w, &*def, &v[..nlanes])?;
            r.wseq += 1;
            *r.dict.add(idx) = SiftSrcDictC {
                id: (core::ptr::without_provenance::<u8>((0x7000_0000_0000_0000u64 + r.wseq) as usize)).cast(),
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
        Ok(w)
    }
}
pub mod meta;
pub(crate) mod ops;
pub mod unit;
