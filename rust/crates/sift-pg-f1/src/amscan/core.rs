use crate::abi::ws::{SiftColSelC, SiftColUnitC, sift_r3_mcxt_reset};
use crate::amscan::ordered::{ordered_end_impl, ordered_next_impl, sift_col_ordered_mark, sift_col_ordered_restore};
use crate::amscan::pg::{scan_fields, scan_opaque};
use crate::amscan::{
    COL_LAZY_FIRST, COL_LAZY_MAX, ColScanOpaqueC, amendscan_finish_pg_try, amrescan_copy_keys, emit_tuple_pg_try,
    fetch_end_pg, fill_batch_itup_pg_try, key_to_tid_d, ord_snapshot, returns_str_pg, scan_begin_pg_try,
    tbm_add_tuples_try, tomb_hides_pg_try,
};
use crate::c::sift_host_check_interrupts;
use crate::common::{allocset_create, palloc_typed, pg_alloc_aligned, pg_realloc};
use crate::leaf::scan_visibility::invariant_fail_try;
use crate::scan::filter::{sift_rs_col_filter_points, sift_rs_col_vet};
use crate::scan::point_scope::sift_rs_col_point_next;
use crate::scan::read::{sift_rs_col_row_tids, sift_rs_col_tids};
use crate::scan::source::{sift_col_sel_count, sift_rs_col_close, sift_rs_col_next, sift_rs_col_sel_all};
use crate::scan::{bit_clear, bit_test, host_fail, result_to_status, status_out};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostIndexScan;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
unsafe fn col_scan_end_impl(so: &mut ColScanOpaqueC, keep: bool) -> Result<(), SiftError> {
    unsafe {
        ordered_end_impl(so)?;
        fetch_end_pg(so);
        if !so.src.is_null() && !keep {
            host_result!(sift_rs_col_close(so.src.cast()))?;
            so.src = ptr::null_mut();
            sift_r3_mcxt_reset(so.scx);
        }
        sift_r3_mcxt_reset(so.cxt);
        so.batch = allocset_create(so.cxt, c"sift_col scan batch")?;
        so.started = false;
        so.unsat = false;
        so.recheck = false;
        so.n = 0;
        so.pos = 0;
        so.cap = 0;
        so.tids = ptr::null_mut();
        so.dtids = ptr::null_mut();
        so.ndtids = 0;
        so.ltids = ptr::null_mut();
        so.nlazy = 0;
        so.vals = ptr::null_mut();
        so.nulls = ptr::null_mut();
        so.itup = ptr::null_mut();
        so.fast = 0;
        so.ftup = ptr::null_mut();
        so.funit = false;
        Ok(())
    }
}
unsafe fn keep_tids(
    so: &ColScanOpaqueC,
    snap: &sift_abi::HostSnap,
    tids: &mut [CItemPointerData],
) -> Result<u32, SiftError> {
    if so.log.is_null() {
        return Ok(tids.len() as u32);
    }
    let mut kept = 0;
    for i in 0..tids.len() {
        let mut hides = false;
        unsafe {
            host_result!(tomb_hides_pg_try(so, snap, &tids[i], &mut hides))?;
        }
        if !hides {
            tids[kept] = tids[i];
            kept += 1;
        }
    }
    Ok(kept as u32)
}
unsafe fn keep_unit(
    so: &ColScanOpaqueC,
    snap: &sift_abi::HostSnap,
    unit: &SiftColUnitC,
    sel: &mut SiftColSelC,
) -> Result<u32, SiftError> {
    unsafe {
        let mut kept = 0;
        let rows: Vec<_> = (0..sel.n).filter(|&i| bit_test(sel.bits, i)).collect();
        let tids = sift_rs_col_row_tids(unit, &rows)?;
        for (i, tid) in rows.into_iter().zip(tids) {
            let mut hides = false;
            host_result!(tomb_hides_pg_try(so, snap, &tid, &mut hides))?;
            if hides {
                bit_clear(sel.bits, i);
            } else {
                kept += 1;
            }
        }
        Ok(kept)
    }
}
unsafe fn col_scan_unit(
    so: &mut ColScanOpaqueC,
    snap: &sift_abi::HostSnap,
    unit: &mut SiftColUnitC,
    sel: &mut SiftColSelC,
    vet: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if so.unsat {
            return Ok(false);
        }
        loop {
            let mut has = false;
            host_result!(sift_rs_col_next(so.src.cast(), unit, &mut has))?;
            if !has {
                return Ok(false);
            }
            host_result!(sift_host_check_interrupts())?;
            host_result!(sift_rs_col_sel_all(unit, sel))?;
            let (kept, used) =
                sift_rs_col_filter_points(unit, crate::guard::opt_slice(so.preds, so.npreds.max(0) as usize), sel)?;
            if !kept || sift_col_sel_count(sel) == 0 {
                continue;
            }
            if vet {
                if !so.log.is_null() {
                    (*sel).count = keep_unit(so, snap, unit, sel)?;
                    if (*sel).count == 0 {
                        continue;
                    }
                }
                let mut ok_vet = false;
                host_result!(sift_rs_col_vet(unit, sel, &mut ok_vet))?;
                if !ok_vet {
                    continue;
                }
            }
            so.recheck |= used;
            return Ok(true);
        }
    }
}
unsafe fn col_fill_batch(scan: &HostIndexScan, so: &mut ColScanOpaqueC) -> Result<bool, SiftError> {
    unsafe {
        let mut unit = <SiftColUnitC as FromZeros>::new_zeroed();
        let mut sel = <SiftColSelC as FromZeros>::new_zeroed();
        let (_, _, snap, _, _, want_itup, _) = scan_fields(scan);
        if !col_scan_unit(so, snap, &mut unit, &mut sel, want_itup)? {
            return Ok(false);
        }
        sift_r3_mcxt_reset(so.batch);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(so.batch);
        let body = (|| -> Result<(), SiftError> {
            so.n = sel.count;
            so.pos = 0;
            so.funit = false;
            so.tids = palloc_typed::<CItemPointerData>(so.n.max(1) as usize)?;
            host_result!(sift_rs_col_tids(&unit, &sel, so.tids))?;
            if want_itup {
                host_result!(fill_batch_itup_pg_try(scan, so, &unit, &sel))?;
            }
            Ok(())
        })();
        drop(_old_mcxt);
        body?;
        Ok(true)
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
    so: &mut ColScanOpaqueC,
    pair: bool,
) -> Result<Option<FastBatch<'a>>, SiftError> {
    unsafe {
        if !so.started {
            host_result!(scan_begin_pg_try(scan, so, true))?;
        }
        if !col_fill_batch(scan, so)? {
            return Ok(None);
        }
        if !so.funit || so.nfast != 1 + i32::from(pair) {
            return Err(host_fail(|eb| invariant_fail_try(c"ordered scan expects fixed-size fast batch", eb)));
        }
        let n = so.n as usize;
        let column = |at: usize| {
            let v = &so.fvec[at];
            let nulls = (!v.nulls.is_null()).then(|| crate::guard::opt_slice(v.nulls, n.div_ceil(64)));
            (crate::guard::opt_slice(v.i, n), nulls)
        };
        let (vals, nulls) = column(0);
        let second = pair.then(|| column(1));
        so.pos = so.n;
        Ok(Some(FastBatch { tids: crate::guard::opt_slice(so.tids, n), vals, nulls, second }))
    }
}
unsafe fn col_unordered_next(scan: &HostIndexScan, so: &mut ColScanOpaqueC) -> Result<bool, SiftError> {
    unsafe {
        if !so.started {
            host_result!(scan_begin_pg_try(scan, so, true))?;
            so.tids = so.dtids;
            so.n = so.ndtids;
        }
        loop {
            while so.pos >= so.n {
                if !so.ltids.is_null() {
                    let mut ktids = [0u64; COL_LAZY_MAX as usize];
                    let want = COL_LAZY_MAX.min(COL_LAZY_FIRST.max(so.nlazy.saturating_mul(2)));
                    let got = sift_rs_col_point_next(&mut *so.src, &mut ktids[..want as usize])?;
                    so.n = got;
                    so.pos = 0;
                    if got > 0 {
                        so.nlazy = got;
                        for (i, &k) in ktids[..got as usize].iter().enumerate() {
                            *so.ltids.add(i) = key_to_tid_d(k);
                        }
                        so.tids = so.ltids;
                        continue;
                    }
                    so.ltids = ptr::null_mut();
                }
                if !col_fill_batch(scan, so)? {
                    return Ok(false);
                }
            }
            if !so.log.is_null() {
                let mut hides = false;
                host_result!(tomb_hides_pg_try(so, ord_snapshot(scan), so.tids.add(so.pos as usize), &mut hides))?;
                if hides {
                    so.pos += 1;
                    continue;
                }
            }
            break;
        }
        host_result!(emit_tuple_pg_try(scan, so))?;
        so.pos += 1;
        Ok(true)
    }
}
pub unsafe fn sift_rs_col_getbitmap_inner(
    scan: &HostIndexScan,
    tbm: *mut sift_pg_base::sys::pg::TIDBitmap,
    out: *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut opaque, _, snap, _, _, _, _) = scan_fields(scan);
        let so = opaque.as_mut();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(so.cxt);
        let body = (|| -> Result<i64, SiftError> {
            host_result!(scan_begin_pg_try(scan, so, false))?;
            let mut ntids = 0i64;
            so.ndtids = keep_tids(so, snap, sift_pg_base::guard::opt_slice_mut(so.dtids, so.ndtids as usize))?;
            if so.ndtids > 0 {
                host_result!(tbm_add_tuples_try(tbm.cast(), so.dtids, so.ndtids as i32, true))?;
                ntids += so.ndtids as i64;
            }
            let mut unit = <SiftColUnitC as FromZeros>::new_zeroed();
            let mut sel = <SiftColSelC as FromZeros>::new_zeroed();
            while col_scan_unit(so, snap, &mut unit, &mut sel, false)? {
                if sel.count > so.cap {
                    so.cap = sel.count.max(so.cap * 2);
                    let bytes = so.cap as usize * size_of::<CItemPointerData>();
                    let np = if so.tids.is_null() {
                        pg_alloc_aligned(ptr::null_mut(), bytes, 8, false)?
                    } else {
                        pg_realloc(so.tids.cast(), bytes)?
                    };
                    so.tids = np.cast::<CItemPointerData>();
                }
                host_result!(sift_rs_col_tids(&unit, &sel, so.tids))?;
                sel.count = keep_tids(so, snap, sift_pg_base::guard::opt_slice_mut(so.tids, sel.count as usize))?;
                if sel.count == 0 {
                    continue;
                }
                host_result!(tbm_add_tuples_try(tbm.cast(), so.tids, sel.count as i32, so.recheck))?;
                ntids += sel.count as i64;
            }
            Ok(ntids)
        })();
        drop(_old_mcxt);
        status_out(
            body.and_then(|v| {
                col_scan_end_impl(so, true)?;
                Ok(v)
            }),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_gettuple_inner(
    scan: &HostIndexScan,
    dir: c_int,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        let res = if so.ordered { ordered_next_impl(scan, so, dir) } else { col_unordered_next(scan, so) };
        status_out(res, out, err)
    }
}
pub unsafe fn sift_rs_col_amrescan(
    scan: &HostIndexScan,
    keys: *const sift_pg_base::sys::pg::ScanKeyData,
    _nkeys: c_int,
    _orderbys: *const sift_pg_base::sys::pg::ScanKeyData,
    _norderbys: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        result_to_status(err, col_scan_end_impl(so, true).map(|()| amrescan_copy_keys(scan, keys.cast())))
    }
}
pub unsafe fn sift_rs_col_amendscan(scan: &HostIndexScan, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        result_to_status(
            err,
            (|| -> Result<(), SiftError> {
                ordered_end_impl(so)?;
                let dirty = so.dirty_rows + if !so.src.is_null() { (*so.src).cnt.dirty_rows as i64 } else { 0 };
                fetch_end_pg(so);
                if !so.src.is_null() {
                    host_result!(sift_rs_col_close(so.src.cast()))?;
                }
                amendscan_finish_pg_try(scan, so, dirty)
            })(),
        )
    }
}
pub unsafe fn sift_col_returns_str(desc: *const sift_abi::PgTupleDesc, a: c_int, nleaves: c_int, json: bool) -> bool {
    unsafe { returns_str_pg(desc.cast(), a, nleaves, json) }
}
pub unsafe fn sift_rs_col_ammarkpos(scan: &HostIndexScan, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        if !so.ordered {
            return invariant_fail_try(c"only ordered scan marks position", err);
        }
        result_to_status(err, sift_col_ordered_mark(so))
    }
}
pub unsafe fn sift_rs_col_amrestrpos(scan: &HostIndexScan, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        if !so.ordered {
            return invariant_fail_try(c"only ordered scan restores position", err);
        }
        result_to_status(err, sift_col_ordered_restore(so))
    }
}
pub use crate::amscan::core::sift_rs_col_getbitmap_inner as sift_rs_col_amgetbitmap;
pub use crate::amscan::core::sift_rs_col_gettuple_inner as sift_rs_col_amgettuple;
