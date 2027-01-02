use crate::abi::ws::{
    SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, SIFT_SRC_CAL, SIFT_SRC_PAD, SIFT_SRCZONE_MAX,
    SiftAggGranCountsC, SiftCHeadEntC, SiftColVecC, SiftF1IdxC, SiftSrcBufC, SiftSrcDictC, SiftSrcHistC,
    SiftSrcPresenceC, SiftSrcRollupC, SiftSrcRollupNeedC, SiftSrcUnitAggC, SiftSrcUnitC, SiftSrcVecC, SiftSrcWideC,
    SiftSrcZoneC, col_maint_tick_try, col_scan_note_try, def_value_lanes, sift_col_heap_sbs, sift_col_super,
    sift_col_unit_lazy_dict, sift_col_unit_stored, sift_col_view_size, sift_rs_col_begin_zones, sift_rs_col_close,
    sift_rs_col_lane_n, sift_rs_col_next, sift_rs_col_open, sift_rs_col_row_tids, sift_rs_col_unit_except,
    sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_keeps_except, sift_rs_col_unit_seg_count,
    sift_rs_col_unit_seg_elems, sift_rs_col_zone, srczone_preds_try,
};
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
    sift_srcsel_rows_left, srcsel_fill_impl, srcsel_filter_types_impl, srcsel_ords, srcsel_read_impl,
    srcsel_read_lane_impl, srcsel_unit_impl, srcsel_vet_needed_impl,
};
use crate::store_run::wide::srcwide_build_impl;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_col_api::format::SIFT_COL_MAX_LANES;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef, RelFields};
use sift_pg_base::zero::FromZeros;
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_idx_colsource(impl_ptr: PgRef<'_, c_void>) -> *mut crate::abi::src::SiftColSourceC {
    unsafe { ptr::from_mut((*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>())).cs_mut()) }
}
pub fn sift_f1_units_pruned(src: &crate::abi::src::SiftColSourceC, o: &mut SiftAggGranCountsC) {
    let c = &src.cnt;
    o.pruned_zone += c.units_pruned - c.units_set;
    o.pruned_skip += c.units_set;
    o.point_rows += c.point_rows;
    o.vetted += c.rows_vetted - c.rows_log;
    o.log_vetted += c.rows_log;
}
pub(crate) extern "C" fn sift_rs_f1_idx_source_layout(impl_ptr: PgRef<'_, c_void>) -> *const SiftSrcLayoutC {
    unsafe { ptr::from_ref((*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>())).lay()) }
}
pub extern "C" fn sift_rs_f1_idx_view_size(impl_ptr: PgRef<'_, c_void>) -> usize {
    unsafe { sift_col_view_size((*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>())).cs()) }
}
pub extern "C" fn sift_rs_f1_idx_nsb(impl_ptr: PgRef<'_, c_void>) -> u32 {
    sift_col_heap_sbs(unsafe { (*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>())).cs() })
}
pub extern "C" fn sift_rs_f1_idx_select(impl_ptr: PgRef<'_, c_void>, keep: Option<PgRef<'_, c_void>>) {
    unsafe {
        (*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>()))
            .sel
            .set_keep(keep.and_then(|p| p.as_ptr().cast::<sift_pg_base::abi::engine::SiftFilter>().as_ref()))
    };
}
pub extern "C" fn sift_rs_f1_idx_elems(impl_ptr: PgRef<'_, c_void>, z: Option<&SiftColPruneC>) {
    unsafe { (*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>())).set_elems(z) };
}
pub(crate) extern "C" fn sift_rs_f1_idx_pruned(impl_ptr: PgRef<'_, c_void>, out: &mut SiftAggGranCountsC) {
    unsafe {
        let r = &*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>());
        sift_f1_units_pruned(r.cs(), out);
        out.pruned_zone = out.pruned_zone.wrapping_add(r.sel.units_skipped as u64);
    }
}
pub extern "C" fn sift_rs_f1_idx_super(impl_ptr: PgRef<'_, c_void>, on: bool) {
    sift_col_super(unsafe { (*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>())).cs_mut() }, on);
}
pub(crate) extern "C" fn sift_rs_f1_idx_unit_seg(
    impl_ptr: PgRef<'_, c_void>,
    _unit: &SiftSrcUnitC,
) -> *const sift_pg_col::host::types::SiftColSegmentC {
    unsafe {
        let r = &*(impl_ptr.as_ptr().cast::<SiftF1IdxC<'_>>());
        sift_col_unit_stored(&r.unit).map_or(ptr::null(), |(s, _)| s)
    }
}
pub(crate) fn f1_idx_open_keys_impl<'cx>(
    heap: &'cx sift_abi::HostRel,
    index: &'cx sift_abi::HostRel,
    snapshot: Option<&'cx sift_abi::HostSnap>,
    cx: McxtRef<'cx>,
    view: Option<PgRef<'_, crate::scan::view_mem::ColViewHdrC>>,
    keys: Option<&SiftKeyRangeC>,
) -> Result<&'cx mut SiftF1IdxC<'cx>, SiftError> {
    unsafe {
        let mcxt = cx.as_ptr();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let cs = sift_rs_col_open(
            heap,
            index,
            snapshot.ok_or_else(|| SiftError::invariant("column scan requires a snapshot"))?,
            &*mcxt,
            SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS,
            view,
            keys,
        )?;
        col_scan_note_try(index, cs)?;
        let lay = &*f1_idx_layout_impl(index)?.as_ptr();
        let leaves = opt_slice(lay.leaf, lay.nleaves as usize);
        cx.alloc(SiftF1IdxC::new(cs, lay, leaves, cx, index, heap.oid())?)
    }
}
pub fn sift_rs_f1_idx_close(mut r: sift_pg_base::pg::PgBox<'_, SiftF1IdxC<'_>>) -> Result<(), SiftError> {
    unsafe {
        let dirty_rows = crate::scan::source::ops::sift_col_counters(&*ptr::from_ref(r.cs()).cast()).dirty_rows;
        let indexoid = r.index().oid();
        host_result!(sift_rs_col_close(ptr::from_mut(r.cs_mut()).cast()))?;
        col_maint_tick_try(indexoid, dirty_rows as i64)
    }
}
pub(crate) fn sift_rs_f1_idx_begin(
    r: &mut SiftF1IdxC<'_>,
    sb_lo: u32,
    sb_hi: u32,
    prune: &[SiftSrcPruneC],
) -> Result<(), SiftError> {
    unsafe {
        let mut preds: [SiftColPredC; SIFT_SRCZONE_MAX] = FromZeros::new_zeroed();
        let cxt = r.cxt();
        let n = srczone_preds_try(&mut r.zones, cxt, prune, &mut preds)?;
        let nz = r.zones.nzone as usize;
        let zones = opt_slice(r.zones.zone, nz);
        let preds = &preds[..n as usize];
        let Some(elems) = r.elems() else {
            return sift_rs_col_begin_zones(r.cs_mut(), preds, zones, sb_lo, sb_hi);
        };
        let zbuf = r.ensure_zbuf(nz + 1)?;
        zbuf[..nz].copy_from_slice(zones);
        zbuf[nz] = *elems;
        let zones = opt_slice(zbuf.as_ptr(), nz + 1);
        sift_rs_col_begin_zones(r.cs_mut(), preds, zones, sb_lo, sb_hi)
    }
}
pub(crate) fn sift_rs_f1_idx_next(
    r: &mut SiftF1IdxC<'_>,
    unit: &mut core::mem::MaybeUninit<SiftSrcUnitC>,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        r.sel.compact = false;
        let nrow: u32 = loop {
            let cs_ptr = ptr::from_mut(r.cs_mut());
            let got = sift_rs_col_next(&mut *cs_ptr, &mut r.unit)?;
            if !got {
                *out = false;
                return Ok(());
            }
            r.ugen += 1;
            if let Some(nr) = srcsel_unit_impl(&mut r.sel, &r.unit)? {
                break nr;
            }
        };
        unit.write(SiftSrcUnitC { sb: r.unit.sb, nrow: nrow as i32, nsu: r.unit.nsu });
        *out = true;
        Ok(())
    }
}
pub(crate) fn sift_rs_f1_idx_vet_needed(r: &SiftF1IdxC<'_>, out: &mut bool) -> Result<(), SiftError> {
    let need = { srcsel_vet_needed_impl(&r.unit)? };
    *out = need;
    Ok(())
}
pub(crate) fn sift_rs_f1_idx_tids(
    r: &SiftF1IdxC<'_>,
    rows: &[u32],
    tids: &mut [core::mem::MaybeUninit<CItemPointerData>],
) -> Result<(), SiftError> {
    let ords;
    let rows = if r.sel.compact {
        ords = srcsel_ords(&r.sel, rows)?;
        &ords[..]
    } else {
        rows
    };
    for (dst, tid) in tids.iter_mut().zip({ sift_rs_col_row_tids(&r.unit, rows)? }) {
        dst.write(tid);
    }
    Ok(())
}
fn wide_unit<'a>(r: &'a mut SiftF1IdxC<'_>, leaf: c_int) -> Result<(&'a SiftSrcWideC, &'a SiftSrcDictC), SiftError> {
    unsafe {
        let idx = leaf as usize;
        let (cxt, cs, sel, unit, w, wgen, dict, ugen, wseq) = r.wide_parts(idx);
        if *wgen != ugen {
            let def = crate::scan::source::ops::sift_col_def(ptr::from_ref(cs).cast(), leaf);
            let nlanes = def_value_lanes(&*def) as usize;
            let mut v: [SiftColVecC; SIFT_COL_MAX_LANES as usize] = FromZeros::new_zeroed();
            for (k, vk) in v.iter_mut().take(nlanes).enumerate() {
                srcsel_read_impl(sel, unit, leaf + (k as i32), vk)?;
            }
            w.cxt = cxt.as_ptr();
            srcwide_build_impl(w, &*def, &v[..nlanes])?;
            *wseq += 1;
            *dict = SiftSrcDictC {
                id: (core::ptr::without_provenance::<u8>((0x7000_0000_0000_0000u64 + *wseq) as usize)).cast(),
                n: w.nd,
                off: w.off,
                bytes: w.bytes,
                order: None,
                octx: ptr::null(),
                get: None,
                full: None,
                gctx: ptr::null(),
            };
            *wgen = ugen;
        }
        Ok((w, dict))
    }
}
pub mod meta;
pub(crate) mod ops;
pub mod unit;
