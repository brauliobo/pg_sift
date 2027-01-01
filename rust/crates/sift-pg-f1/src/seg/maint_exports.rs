//! High-level segment maintenance operations on `Segment`.
use super::maint::*;
use crate::abi::bm::{SIFT_SEG_SCOPE, SiftMemTrackerC, pg_mem_init_sub};
use crate::core::batch::sift_cbatch_create;
use crate::core::{SIFT_COL_UNIT_MAX_ROWS, SIFT_COLZ_OVERFLOW, SiftCUnitViewC};
use crate::seg::core::{cseg_live, cseg_unit_view, unit_dirty};
use crate::seg::seg_corrupt;
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zones;
use sift_abi::bits::mask_words;

use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
    let mut live = vec![0u64; mask_words(SIFT_COL_UNIT_MAX_ROWS as usize)];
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
                    let z = leaf_zones(seg, c as i32)?;
                    if !z.any_ovf || (z.flags[u as usize] & SIFT_COLZ_OVERFLOW) == 0 || !unit_dirty(seg, u)? {
                        continue;
                    }
                    if !decoded {
                        decode_unit(seg, u, &mut *live, None, None)?;
                        decoded = true;
                    }
                    let col = &opt_slice((&*live).col, ncols)[c];
                    stale = col.ovf.is_null()
                        || opt_slice(col.ovf, (col.n as usize).div_ceil(64)).iter().all(|&word| word == 0);
                }
            }
            Ok(stale)
        })
    }
}
pub(crate) fn reap_overflow(
    seg: Segment<'_>,
    mut dead: impl FnMut(u64) -> Result<bool, SiftError>,
) -> Result<i64, SiftError> {
    unsafe {
        crate::scope::floor_sample::with_switched_mcxt(c"sift_col reap overflow", |cx| {
            let mut mt = SiftMemTrackerC::default();
            let budget = crate::c::sift_host_mem_budget_bytes(sift_alloc::BudgetClass::MaintMem as u8, 1, 1);
            pg_mem_init_sub(&mut mt, c"col_orphan_sweep", sift_pg_base::pg::context(cx), budget)?;
            let b = sift_cbatch_create(cx, seg.schema);
            let ncols = seg.columns().len();
            let sbdir = seg.units();
            let mut live = vec![0u64; mask_words(SIFT_COL_UNIT_MAX_ROWS as usize)];
            let mut gone = vec![0u64; SIFT_COL_UNIT_MAX_ROWS as usize];
            let mut removed = 0i64;
            for (u_idx, r) in sbdir.iter().enumerate() {
                let u = u_idx as u32;
                let mut flagged = false;
                for c in 0..ncols {
                    let z = leaf_zones(seg, c as i32)?;
                    flagged |= z.any_ovf && (z.flags[u_idx] & SIFT_COLZ_OVERFLOW) != 0;
                }
                if !flagged {
                    continue;
                }
                decode_unit(seg, u, &mut *b, None, None)?;
                crate::leaf::segment_callbacks::pg_mem_assert_within(&mut mt)?;
                cseg_live(seg, u, &mut live)?;
                let br = &*b;
                let bkeys = opt_slice(br.keys, br.nrows as usize);
                let mut j = 0u32;
                let mut nd = 0usize;
                for i in 0..r.nrows {
                    if !sift_abi::bits::bit_test(&live, i as usize) {
                        continue;
                    }
                    let row_j = j;
                    j += 1;
                    if batch_row_ovf(br, row_j) && dead(bkeys[row_j as usize])? {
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
pub(crate) fn bulkdelete(
    seg: Segment<'_>,
    mut is_dead: impl FnMut(u64) -> Result<bool, SiftError>,
    stats: &mut sift_pg_base::sys::pg::IndexBulkDeleteResult,
) -> Result<i64, SiftError> {
    unsafe {
        let scope = (seg.entry.flags & SIFT_SEG_SCOPE) != 0;
        let sbdir = seg.units();
        let max_rows = sbdir.iter().map(|r| r.nrows).max().unwrap_or(0).min(SIFT_COL_UNIT_MAX_ROWS) as usize;
        let live_words = mask_words((max_rows as u32) as usize);
        let total = 2 * max_rows + live_words;
        let memory = McxtRef::from_raw(core::ptr::null_mut());
        let mut scratch = memory.zeroed_slice::<u64>(total)?;
        let (dead, rest) = scratch.split_at_mut(max_rows);
        let (keys, live) = rest.split_at_mut(max_rows);
        let (mut removed, mut kept_tuples) = (0i64, 0i64);
        for (u_idx, r) in sbdir.iter().enumerate() {
            let u = u_idx as u32;
            crate::seg::core_exports::unit_keys(seg, u, keys)?;
            cseg_live(seg, u, live)?;
            let mut nd = 0usize;
            for i in 0..r.nrows {
                if ((live[(i / 64) as usize] >> (i % 64)) & 1) == 0 {
                    continue;
                }
                if is_dead(keys[i as usize])? {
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
        stats.num_index_tuples += kept_tuples as f64;
        if !scope {
            stats.tuples_removed += removed as f64;
        }
        Ok(removed)
    }
}
pub(crate) fn clear_rows(seg: Segment<'_>, u: u32, rows: &[u32]) -> Result<i64, SiftError> {
    let r = &seg.units()[u as usize];
    let mut live = vec![0u64; mask_words(r.nrows as usize).max(8)];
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
