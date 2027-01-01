//! High-level segment maintenance operations on `Segment`.
use super::maint::*;
use crate::abi::bm::{SIFT_SEG_SCOPE, SiftMemTrackerC, sift_r3_mem_init_sub};
use crate::core::batch::sift_cbatch_create;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys};
use crate::core::{SIFT_COL_UNIT_MAX_ROWS, SIFT_COLZ_OVERFLOW, SiftCUnitViewC};
use crate::seg::core::{cseg_live, cseg_unit, cseg_unit_view, unit_dirty};
use crate::seg::seg_corrupt;
use crate::seg::segment::Segment;
use crate::seg::zone_prune::zone_arrays;
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
fn mark_dead_and_check(seg: Segment<'_>, r: &super::SiftColSBRefC, dead: &[u64]) -> Result<(), SiftError> {
    let sbidx = r.id - seg.header().sb_lo;
    sift_r3_mark_dirty_clear(seg, sbidx, dead)?;
    crate::pg::error::check_interrupts()
}
pub(crate) unsafe fn find_live(
    seg: Segment<'_>,
    keys: &[u64],
    idx: Option<&crate::core::SiftAddrIdxC>,
    mut on_unit: impl FnMut(u32, &[u32], &[u64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cap = (keys.len().min(SIFT_COL_UNIT_MAX_ROWS as usize)).max(1);
    let mut rows = vec![0u32; cap];
    let mut at = vec![0u64; cap];
    let mut live = vec![0u64; crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
    for u in 0..seg.nsb {
        let mut v = SiftCUnitViewC::default();
        let nl = unsafe { unit_live_rows(seg, u, keys, idx, &mut rows, &mut at, &mut live, &mut v)? };
        if nl == 0 {
            continue;
        }
        on_unit(u, &rows[..nl as usize], &at[..nl as usize])?;
    }
    Ok(())
}
pub(crate) fn stale_ovf(seg: Segment<'_>) -> Result<bool, SiftError> {
    unsafe {
        crate::scope::floor_sample::with_switched_mcxt(c"sift_col stale overflow", |cx| {
            let live = sift_cbatch_create(cx, seg.schema);
            let (ncols, mut stale) = (seg.columns().len(), false);
            for u in 0..seg.nsb {
                if stale {
                    break;
                }
                let mut decoded = false;
                for c in 0..ncols {
                    if stale {
                        break;
                    }
                    let z = &*zone_arrays(seg, c as i32)?;
                    if !z.any_ovf
                        || (opt_slice(z.flags, seg.nsb as usize)[u as usize] & SIFT_COLZ_OVERFLOW) == 0
                        || !unit_dirty(seg, u)?
                    {
                        continue;
                    }
                    if !decoded {
                        decode_unit(seg, u, live, None, (core::ptr::null(), core::ptr::null_mut()))?;
                        decoded = true;
                    }
                    let col = &opt_slice((&*live).col, ncols)[c];
                    stale = !vals_have_ovf(col.ovf, col.n);
                }
            }
            Ok(stale)
        })
    }
}
pub(crate) unsafe fn reap_overflow(
    seg: Segment<'_>,
    dead_fn: *const c_void,
    arg: *mut c_void,
) -> Result<i64, SiftError> {
    unsafe {
        crate::scope::floor_sample::with_switched_mcxt(c"sift_col reap overflow", |cx| {
            let mut mt = SiftMemTrackerC::default();
            let budget = crate::c::sift_host_mem_budget_bytes(sift_alloc::BudgetClass::MaintMem as u8, 1, 1);
            host_result!(sift_r3_mem_init_sub(&mut mt, c"col_orphan_sweep".as_ptr(), cx, budget))?;
            let b = sift_cbatch_create(cx, seg.schema);
            let ncols = seg.columns().len();
            let sbdir = seg.units();
            let mut live = vec![0u64; crate::seg::net::col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
            let mut gone = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
            let mut removed = 0i64;
            for (u_idx, r) in sbdir.iter().enumerate() {
                let u = u_idx as u32;
                let mut flagged = false;
                for c in 0..ncols {
                    let z = &*zone_arrays(seg, c as i32)?;
                    flagged |= z.any_ovf && (opt_slice(z.flags, seg.nsb as usize)[u_idx] & SIFT_COLZ_OVERFLOW) != 0;
                }
                if !flagged {
                    continue;
                }
                decode_unit(seg, u, b, None, (core::ptr::null(), core::ptr::null_mut()))?;
                crate::leaf::segment_callbacks::mem_assert_within(&mut mt)?;
                cseg_live(seg, u, &mut live)?;
                let br = &*b;
                let bkeys = opt_slice(br.keys, br.nrows as usize);
                let mut j = 0u32;
                let mut nd = 0usize;
                for i in 0..r.nrows {
                    if !bit_test(live.as_ptr(), i) {
                        continue;
                    }
                    let row_j = j;
                    j += 1;
                    if batch_row_ovf(br, row_j) && sift_r3_call_dead_cb(dead_fn, arg, bkeys[row_j as usize])? {
                        gone[nd] = r.rank_base + u64::from(i);
                        nd += 1;
                    }
                }
                if nd == 0 {
                    continue;
                }
                mark_dead_and_check(seg, r, &gone[..nd])?;
                removed += nd as i64;
            }
            Ok(removed)
        })
    }
}
pub(crate) unsafe fn bulkdelete(
    seg: Segment<'_>,
    cb: *const c_void,
    cbstate: *mut c_void,
    stats: *mut sift_pg_base::sys::pg::IndexBulkDeleteResult,
) -> Result<i64, SiftError> {
    unsafe {
        let scope = (seg.entry.flags & SIFT_SEG_SCOPE) != 0;
        let sbdir = seg.units();
        let max_rows = sbdir.iter().map(|r| r.nrows).max().unwrap_or(0).min(SIFT_COL_UNIT_MAX_ROWS) as usize;
        let live_words = crate::seg::net::col_nwords(max_rows as u32);
        let total = 2 * max_rows + live_words;
        let p: *mut u64 = crate::common::pg_alloc_aligned(core::ptr::null_mut(), total.max(1) * 8, 8, true)?.cast();
        let (dead, rest) = opt_slice_mut(p, total).split_at_mut(max_rows);
        let (keys, live) = rest.split_at_mut(max_rows);
        let (mut removed, mut kept_tuples) = (0i64, 0i64);
        for (u_idx, r) in sbdir.iter().enumerate() {
            let (u, mut v) = (u_idx as u32, SiftCUnitViewC::default());
            let (rec, len) = cseg_unit(seg, u)?;
            if !sift_cunit_parse(rec, len, seg.schema, &mut v) || v.nrows != r.nrows || (r.nrows as usize) > max_rows {
                return Err(seg_corrupt(format!("Unit {u} (SB {}) does not parse.", r.id)));
            }
            host_result!(sift_rs_cunit_keys(&v, r.id, keys.as_mut_ptr()))?;
            cseg_live(seg, u, live)?;
            let mut nd = 0usize;
            for i in 0..r.nrows {
                if ((live[(i / 64) as usize] >> (i % 64)) & 1) == 0 {
                    continue;
                }
                let is_dead = sift_r3_call_dead_cb(cb, cbstate, keys[i as usize])?;
                if is_dead {
                    dead[nd] = r.rank_base + u64::from(i);
                    nd += 1;
                } else if !scope {
                    kept_tuples += 1;
                }
            }
            if nd == 0 {
                continue;
            }
            mark_dead_and_check(seg, r, &dead[..nd])?;
            removed += nd as i64;
        }
        sift_r3_bulkdelete_stats_add(stats, kept_tuples, if scope { 0 } else { removed });
        Ok(removed)
    }
}
pub(crate) fn clear_rows(seg: Segment<'_>, u: u32, rows: &[u32]) -> Result<i64, SiftError> {
    let r = &seg.units()[u as usize];
    let mut live = vec![0u64; crate::seg::net::col_nwords(r.nrows).max(8)];
    let mut dead: Vec<u64> = Vec::with_capacity(rows.len());
    cseg_live(seg, u, &mut live)?;
    for &row in rows {
        if ((live[(row / 64) as usize] >> (row % 64)) & 1) != 0 {
            dead.push(r.rank_base + u64::from(row));
        }
    }
    if !dead.is_empty() {
        let sbidx = r.id - seg.header().sb_lo;
        sift_r3_mark_dirty_clear(seg, sbidx, &dead)?;
    }
    Ok(dead.len() as i64)
}
pub(crate) fn row_keys(seg: Segment<'_>, u: u32, rows: &[u32], out: &mut [u64]) -> Result<(), SiftError> {
    let mut v = SiftCUnitViewC::default();
    let id = seg.units()[u as usize].id;
    if !cseg_unit_view(seg, u, &mut v)? {
        return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
    }
    let sb = if v.keyed { 0 } else { id };
    // SAFETY: `v` is parsed and `rows`/`out` have matching lengths.
    unsafe { sift_r3_cunit_row_keys(&mut v, sb, rows, out) }
}
pub(crate) fn clear_keys(seg: Segment<'_>, keys: &[u64]) -> Result<i64, SiftError> {
    let cap = (keys.len().min(SIFT_COL_UNIT_MAX_ROWS as usize)).max(1);
    let mut dead = vec![0u64; cap];
    let mut removed = 0i64;
    let sbdir = seg.units();
    // SAFETY: `idx` is null, so `find_live` uses the safe slice path.
    unsafe {
        find_live(seg, keys, None, |u, rows, _at| {
            let r = &sbdir[u as usize];
            for (i, &row) in rows.iter().enumerate() {
                dead[i] = r.rank_base + u64::from(row);
            }
            mark_dead_and_check(seg, r, &dead[..rows.len()])?;
            removed += rows.len() as i64;
            Ok(())
        })?;
    }
    Ok(removed)
}
