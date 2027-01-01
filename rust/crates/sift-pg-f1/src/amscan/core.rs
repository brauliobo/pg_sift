use crate::abi::ws::{SiftColSelC, SiftColUnitC, sift_r3_mcxt_reset};
use crate::amscan::ordered::{ordered_end_impl, ordered_next_impl, sift_col_ordered_mark, sift_col_ordered_restore};
use crate::amscan::pg::{scan_fields, scan_opaque};
use crate::amscan::{
    AmScan, COL_LAZY_FIRST, COL_LAZY_MAX, amendscan_finish_pg_try, amrescan_copy_keys, emit_tuple_pg_try, fetch_end_pg,
    fill_batch_itup_pg_try, key_to_tid_d, ord_snapshot, returns_str_pg, scan_begin_pg_try, tbm_add_tuples_try,
    tomb_hides_pg_try,
};
use crate::c::sift_host_check_interrupts;
use crate::common::allocset_create;
use crate::leaf::scan_visibility::invariant_fail_try;
use crate::scan::filter::{sift_rs_col_filter_points, sift_rs_col_vet};
use crate::scan::host_fail;
use crate::scan::point_scope::sift_rs_col_point_next;
use crate::scan::read::{sift_rs_col_row_tids, sift_rs_col_tids};
use crate::scan::source::{sift_col_sel_count, sift_rs_col_next, sift_rs_col_sel_all};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostIndexScan;
use sift_abi::bits::{bit_clear, bit_test};
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::host_result;
unsafe fn col_scan_end_impl(so: &mut AmScan) -> Result<(), SiftError> {
    unsafe {
        ordered_end_impl(so)?;
        fetch_end_pg(so);
        sift_r3_mcxt_reset(so.cxt);
        so.batch = allocset_create(so.cxt.as_ref(), c"sift_col scan batch")?.into_raw();
        so.started = false;
        so.unsat = false;
        so.recheck = false;
        so.pos = 0;
        so.tids.clear();
        so.first.clear();
        so.defs.clear();
        so.preds.clear();
        so.lazy = None;
        so.vals.clear();
        so.nulls.clear();
        so.itup = ptr::null_mut();
        so.columns.clear();
        so.fast = None;
        so.ftup = None;
        so.funit = false;
        Ok(())
    }
}
unsafe fn add_bitmap(
    so: &mut AmScan,
    snap: &sift_abi::HostSnap,
    tbm: &mut sift_pg_base::sys::pg::TIDBitmap,
    recheck: bool,
) -> Result<i64, SiftError> {
    let mut kept = so.tids.len();
    if !so.log.is_null() {
        kept = 0;
        for i in 0..so.tids.len() {
            if !unsafe { tomb_hides_pg_try(so, snap, &so.tids[i])? } {
                so.tids[kept] = so.tids[i];
                kept += 1;
            }
        }
    }
    if kept > 0 {
        unsafe { tbm_add_tuples_try(tbm, &so.tids[..kept], recheck)? };
    }
    Ok(kept as i64)
}
unsafe fn keep_unit(
    so: &AmScan,
    snap: &sift_abi::HostSnap,
    unit: &SiftColUnitC,
    sel: &mut SiftColSelC,
) -> Result<u32, SiftError> {
    unsafe {
        let mut kept = 0;
        let mut bits =
            crate::common::row_mask(crate::guard::opt_slice_mut(sel.bits, sel.nwords as usize), sel.n as usize)?;
        let rows: Vec<_> = (0..sel.n).filter(|&i| bit_test(&bits, i as usize)).collect();
        let tids = sift_rs_col_row_tids(unit, &rows)?;
        for (i, tid) in rows.into_iter().zip(tids) {
            if tomb_hides_pg_try(so, snap, &tid)? {
                bit_clear(&mut bits, i as usize);
            } else {
                kept += 1;
            }
        }
        Ok(kept)
    }
}
unsafe fn col_scan_unit(
    so: &mut AmScan,
    snap: &sift_abi::HostSnap,
    tuple: Option<&HostIndexScan>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut unit = SiftColUnitC::default();
        let mut sel = SiftColSelC::default();
        let vet = tuple.is_some_and(|scan| scan_fields(scan).want_itup);
        while !so.unsat && sift_rs_col_next(so.source.get()?, &mut unit)? {
            host_result!(sift_host_check_interrupts())?;
            sift_rs_col_sel_all(&unit, &mut sel)?;
            let (kept, used) = sift_rs_col_filter_points(&unit, &so.preds, &mut sel)?;
            if !kept || sift_col_sel_count(&mut sel) == 0 {
                continue;
            }
            if vet {
                if !so.log.is_null() {
                    sel.count = keep_unit(so, snap, &unit, &mut sel)?;
                    if sel.count == 0 {
                        continue;
                    }
                }
                if !sift_rs_col_vet(&unit, &mut sel)? {
                    continue;
                }
            }
            so.recheck |= used;
            let _batch = tuple.map(|_| {
                sift_r3_mcxt_reset(so.batch);
                so.pos = 0;
                so.funit = false;
                sift_pg_base::pg::PgMcxtGuard::switch(so.batch)
            });
            so.tids.resize(sel.count as usize, CItemPointerData::default())?;
            sift_rs_col_tids(&unit, &sel, &mut so.tids)?;
            if let Some(scan) = tuple.filter(|_| vet) {
                fill_batch_itup_pg_try(scan, so, &unit, &sel)?;
            }
            return Ok(true);
        }
        Ok(false)
    }
}
/// The key columns of one unit of rows.
pub(crate) struct FastBatch<'a> {
    pub tids: &'a [CItemPointerData],
    pub vals: &'a [i64],
    pub nulls: Option<&'a [u64]>,
    /// The second key column of a pair scan.
    pub second: Option<(&'a [i64], Option<&'a [u64]>)>,
}
/// The next unit of an ordered scan that sorts. The batch is the one of `so` until the next call.
pub(crate) unsafe fn unordered_batch_impl<'a>(
    scan: &HostIndexScan,
    so: &'a mut AmScan,
    pair: bool,
) -> Result<Option<FastBatch<'a>>, SiftError> {
    unsafe {
        if !so.started {
            scan_begin_pg_try(scan, so, true)?;
        }
        if !col_scan_unit(so, scan_fields(scan).snapshot()?, Some(scan))? {
            return Ok(None);
        }
        if !so.funit || so.columns.len() != 1 + usize::from(pair) {
            return Err(host_fail(|eb| invariant_fail_try(c"ordered scan expects fixed-size fast batch", eb)));
        }
        let n = so.tids.len();
        let column = |at: usize| {
            let v = &so.columns[at].vector;
            let nulls = (!v.nulls.is_null()).then(|| crate::guard::opt_slice(v.nulls, n.div_ceil(64)));
            (crate::guard::opt_slice(v.i, n), nulls)
        };
        let (vals, nulls) = column(0);
        let second = pair.then(|| column(1));
        so.pos = n;
        Ok(Some(FastBatch { tids: &so.tids, vals, nulls, second }))
    }
}
unsafe fn col_unordered_next(scan: &HostIndexScan, so: &mut AmScan) -> Result<bool, SiftError> {
    unsafe {
        if !so.started {
            scan_begin_pg_try(scan, so, true)?;
        }
        loop {
            while so.pos >= so.tids.len() {
                if let Some(last) = so.lazy {
                    let mut ktids = [0u64; COL_LAZY_MAX as usize];
                    let want = COL_LAZY_MAX.min(COL_LAZY_FIRST.max(last.saturating_mul(2)));
                    let got = sift_rs_col_point_next(so.source.get()?, &mut ktids[..want as usize])?;
                    so.pos = 0;
                    so.tids.clear();
                    so.lazy = (got > 0).then_some(got);
                    if got > 0 {
                        for &key in &ktids[..got as usize] {
                            so.tids.push(key_to_tid_d(key))?;
                        }
                        continue;
                    }
                }
                if !col_scan_unit(so, scan_fields(scan).snapshot()?, Some(scan))? {
                    return Ok(false);
                }
            }
            if !so.log.is_null() && tomb_hides_pg_try(so, ord_snapshot(scan)?, &so.tids[so.pos])? {
                so.pos += 1;
                continue;
            }
            break;
        }
        emit_tuple_pg_try(scan, so)?;
        so.pos += 1;
        Ok(true)
    }
}
pub(super) unsafe fn bitmap(
    scan: &HostIndexScan,
    tbm: &mut sift_pg_base::sys::pg::TIDBitmap,
) -> Result<i64, SiftError> {
    unsafe {
        let so = scan_opaque(scan)?;
        let snap = ord_snapshot(scan)?;
        let guard = sift_pg_base::pg::PgMcxtGuard::switch(so.cxt);
        scan_begin_pg_try(scan, so, false)?;
        let mut ntids = add_bitmap(so, snap, tbm, true)?;
        while col_scan_unit(so, snap, None)? {
            ntids += add_bitmap(so, snap, tbm, so.recheck)?;
        }
        drop(guard);
        col_scan_end_impl(so)?;
        Ok(ntids)
    }
}
pub(super) unsafe fn next_tuple(scan: &HostIndexScan, dir: c_int) -> Result<bool, SiftError> {
    unsafe {
        let so = scan_opaque(scan)?;
        if so.ordered { ordered_next_impl(scan, so, dir) } else { col_unordered_next(scan, so) }
    }
}
pub(super) unsafe fn rescan(
    scan: &HostIndexScan,
    keys: &[sift_pg_base::sys::pg::ScanKeyData],
) -> Result<(), SiftError> {
    unsafe {
        col_scan_end_impl(scan_opaque(scan)?)?;
        amrescan_copy_keys(scan, keys);
    }
    Ok(())
}
pub(super) unsafe fn end_scan(scan: &HostIndexScan) -> Result<(), SiftError> {
    unsafe {
        let owner = scan_fields(scan).owner()?;
        let mut so = owner.take().ok_or_else(|| SiftError::invariant("index scan has ended"))?;
        ordered_end_impl(&mut so)?;
        fetch_end_pg(&mut so);
        so.dirty_rows += so.source.close()?.unwrap_or_default();
        let dirty = so.dirty_rows;
        amendscan_finish_pg_try(scan, &mut so, dirty)
    }
}
pub unsafe fn sift_col_returns_str(desc: &sift_abi::PgTupleDesc, a: c_int, nleaves: c_int, json: bool) -> bool {
    unsafe { returns_str_pg(desc, a, nleaves, json) }
}
pub(super) unsafe fn position(scan: &HostIndexScan, restore: bool) -> Result<(), SiftError> {
    let so = unsafe { scan_opaque(scan)? };
    if !so.ordered {
        let message =
            if restore { c"only ordered scan restores position" } else { c"only ordered scan marks position" };
        return Err(host_fail(|eb| invariant_fail_try(message, eb)));
    }
    if restore { sift_col_ordered_restore(so) } else { sift_col_ordered_mark(so) }
}
