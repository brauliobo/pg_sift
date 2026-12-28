use crate::abi::ws::{
    SiftColSelC, SiftColUnitC, allocset_create, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
};
use crate::amscan::ordered::{
    ordered_end_impl, ordered_next_impl, sift_col_ordered_mark, sift_col_ordered_restore,
};
use crate::amscan::{
    COL_LAZY_FIRST, COL_LAZY_MAX, ColScanOpaqueC, amendscan_finish_pg_try, amrescan_copy_keys,
    emit_tuple_pg_try, fetch_end_pg, fill_batch_itup_pg_try, key_to_tid_d, ord_snapshot,
    ord_want_itup, returns_str_pg, scan_begin_pg_try, scan_opaque, tbm_add_tuples_try,
    tomb_hides_pg_try,
};
use crate::c::sift_host_check_interrupts;
use crate::leaf::scan_visibility::invariant_fail_try;
use crate::scan::filter::{sift_rs_col_filter_points, sift_rs_col_vet};
use crate::scan::point_scope::sift_rs_col_point_next;
use crate::scan::read::{sift_rs_col_row_tids, sift_rs_col_tids};
use crate::scan::source::{
    sift_col_counters, sift_col_sel_count, sift_rs_col_close, sift_rs_col_next, sift_rs_col_sel_all,
};
use crate::scan::{bit_clear, bit_test, check_status, palloc_try, repalloc_try};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
unsafe fn col_scan_end_impl(
    so: *mut ColScanOpaqueC,
    keep: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        ordered_end_impl(so, err)?;
        fetch_end_pg(so);
        if !(*so).src.is_null() && !keep {
            check_status(sift_rs_col_close((*so).src.cast(), err))?;
            (*so).src = ptr::null_mut();
            sift_r3_mcxt_reset((*so).scx);
        }
        sift_r3_mcxt_reset((*so).cxt);
        check_status(allocset_create(
            (*so).cxt,
            c"sift_col scan batch".as_ptr(),
            &mut (*so).batch,
            err,
        ))?;
        (*so).started = false;
        (*so).unsat = false;
        (*so).recheck = false;
        (*so).n = 0;
        (*so).pos = 0;
        (*so).cap = 0;
        (*so).tids = ptr::null_mut();
        (*so).dtids = ptr::null_mut();
        (*so).ndtids = 0;
        (*so).ltids = ptr::null_mut();
        (*so).nlazy = 0;
        (*so).vals = ptr::null_mut();
        (*so).nulls = ptr::null_mut();
        (*so).itup = ptr::null_mut();
        (*so).fast = 0;
        (*so).ftup = ptr::null_mut();
        (*so).funit = false;
        Ok(())
    }
}
unsafe fn col_tomb_keep(
    so: *mut ColScanOpaqueC,
    snap: *mut sift_abi::HostSnap,
    tids: *mut CItemPointerData,
    n: u32,
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        if (*so).log.is_null() {
            return Ok(n);
        }
        let mut m = 0u32;
        for i in 0..n {
            if !unit.is_null() {
                if !bit_test((*sel).bits, i) {
                    continue;
                }
                let mut tid = <CItemPointerData as FromZeros>::new_zeroed();
                check_status(sift_rs_col_row_tids(unit, &i, 1, &mut tid, err))?;
                let mut hides = false;
                check_status(tomb_hides_pg_try(so, snap, &tid, &mut hides, err))?;
                if hides {
                    bit_clear((*sel).bits, i);
                } else {
                    m += 1;
                }
            } else {
                let mut hides = false;
                check_status(tomb_hides_pg_try(
                    so,
                    snap,
                    tids.add(i as usize),
                    &mut hides,
                    err,
                ))?;
                if !hides {
                    *tids.add(m as usize) = *tids.add(i as usize);
                    m += 1;
                }
            }
        }
        Ok(m)
    }
}
unsafe fn col_scan_unit(
    so: *mut ColScanOpaqueC,
    snap: *mut sift_abi::HostSnap,
    unit: &mut SiftColUnitC,
    sel: &mut SiftColSelC,
    vet: bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (*so).unsat {
            return Ok(false);
        }
        loop {
            let mut has = false;
            check_status(sift_rs_col_next((*so).src.cast(), unit, &mut has, err))?;
            if !has {
                return Ok(false);
            }
            check_status(sift_host_check_interrupts(err))?;
            check_status(sift_rs_col_sel_all(unit, sel, err))?;
            let (mut used, mut kept) = (false, false);
            check_status(sift_rs_col_filter_points(
                unit,
                (*so).preds,
                (*so).npreds,
                sel,
                &mut used,
                &mut kept,
                err,
            ))?;
            if !kept || sift_col_sel_count(sel) == 0 {
                continue;
            }
            if vet {
                if !(*so).log.is_null() {
                    (*sel).count =
                        col_tomb_keep(so, snap, ptr::null_mut(), (*sel).n, unit, sel, err)?;
                    if (*sel).count == 0 {
                        continue;
                    }
                }
                let mut ok_vet = false;
                check_status(sift_rs_col_vet(unit, sel, &mut ok_vet, err))?;
                if !ok_vet {
                    continue;
                }
            }
            (*so).recheck |= used;
            return Ok(true);
        }
    }
}
unsafe fn col_fill_batch(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let so = scan_opaque(scan);
        let mut unit = <SiftColUnitC as FromZeros>::new_zeroed();
        let mut sel = <SiftColSelC as FromZeros>::new_zeroed();
        if !col_scan_unit(
            so,
            ord_snapshot(scan),
            &mut unit,
            &mut sel,
            ord_want_itup(scan),
            err,
        )? {
            return Ok(false);
        }
        sift_r3_mcxt_reset((*so).batch);
        let old = sift_r3_mcxt_switch((*so).batch);
        let body = (|| -> Result<(), SiftStatus> {
            (*so).n = sel.count;
            (*so).pos = 0;
            (*so).funit = false;
            let mut tp = ptr::null_mut();
            check_status(palloc_try(
                (*so).n.max(1) as usize * size_of::<CItemPointerData>(),
                &mut tp,
                err,
            ))?;
            (*so).tids = tp as *mut CItemPointerData;
            check_status(sift_rs_col_tids(&unit, &sel, (*so).tids, err))?;
            if ord_want_itup(scan) {
                check_status(fill_batch_itup_pg_try(scan, so, &unit, &sel, err))?;
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        body?;
        Ok(true)
    }
}
pub(crate) struct UnorderedBatchImplArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) scan: *mut sift_abi::HostIndexScan,
    pub(crate) n: &'a0 mut u32,
    pub(crate) tids: &'a1 mut *const CItemPointerData,
    pub(crate) vals: &'a2 mut *const i64,
    pub(crate) nulls: &'a3 mut *const u64,
    pub(crate) vals2: *mut *const i64,
    pub(crate) nulls2: *mut *const u64,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn unordered_batch_impl(
    UnorderedBatchImplArgs {
        scan,
        n,
        tids,
        vals,
        nulls,
        vals2,
        nulls2,
        err,
    }: UnorderedBatchImplArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let so = scan_opaque(scan);
        if !(*so).started {
            check_status(scan_begin_pg_try(scan, true, err))?;
        }
        if !col_fill_batch(scan, err)? {
            return Ok(false);
        }
        let want_nfast = if !vals2.is_null() { 2 } else { 1 };
        if !(*so).funit || (*so).nfast != want_nfast {
            return Err(invariant_fail_try(
                c"ordered scan expects fixed-size fast batch".as_ptr(),
                err,
            ));
        }
        *n = (*so).n;
        *tids = (*so).tids;
        *vals = (*so).fvec[0].i;
        *nulls = (*so).fvec[0].nulls;
        if !vals2.is_null() {
            *vals2 = (*so).fvec[1].i;
            *nulls2 = (*so).fvec[1].nulls;
        }
        (*so).pos = (*so).n;
        Ok(true)
    }
}
unsafe fn col_unordered_next(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let so = scan_opaque(scan);
        if !(*so).started {
            check_status(scan_begin_pg_try(scan, true, err))?;
            (*so).tids = (*so).dtids;
            (*so).n = (*so).ndtids;
        }
        loop {
            while (*so).pos >= (*so).n {
                if !(*so).ltids.is_null() {
                    let mut ktids = [0u64; COL_LAZY_MAX as usize];
                    let want = COL_LAZY_MAX.min(COL_LAZY_FIRST.max((*so).nlazy.saturating_mul(2)));
                    let mut got = 0u32;
                    check_status(crate::guard::run_ffi(err, || {
                        sift_rs_col_point_next((*so).src, ktids.as_mut_ptr(), want, &mut got)
                    }))?;
                    (*so).n = got;
                    (*so).pos = 0;
                    if got > 0 {
                        (*so).nlazy = got;
                        for (i, &k) in ktids[..got as usize].iter().enumerate() {
                            *(*so).ltids.add(i) = key_to_tid_d(k);
                        }
                        (*so).tids = (*so).ltids;
                        continue;
                    }
                    (*so).ltids = ptr::null_mut();
                }
                if !col_fill_batch(scan, err)? {
                    return Ok(false);
                }
            }
            if !(*so).log.is_null() {
                let mut hides = false;
                check_status(tomb_hides_pg_try(
                    so,
                    ord_snapshot(scan),
                    (*so).tids.add((*so).pos as usize),
                    &mut hides,
                    err,
                ))?;
                if hides {
                    (*so).pos += 1;
                    continue;
                }
            }
            break;
        }
        check_status(emit_tuple_pg_try(scan, so, err))?;
        (*so).pos += 1;
        Ok(true)
    }
}
pub unsafe fn sift_rs_col_getbitmap_inner(
    scan: *mut sift_abi::HostIndexScan,
    tbm: *mut sift_abi::handles::TIDBitmap,
    out: *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        let old = sift_r3_mcxt_switch((*so).cxt);
        let snap = ord_snapshot(scan);
        let body = (|| -> Result<i64, SiftStatus> {
            check_status(scan_begin_pg_try(scan, false, err))?;
            let mut ntids = 0i64;
            (*so).ndtids = col_tomb_keep(
                so,
                snap,
                (*so).dtids,
                (*so).ndtids,
                ptr::null(),
                ptr::null_mut(),
                err,
            )?;
            if (*so).ndtids > 0 {
                check_status(tbm_add_tuples_try(
                    tbm.cast(),
                    (*so).dtids,
                    (*so).ndtids as i32,
                    true,
                    err,
                ))?;
                ntids += (*so).ndtids as i64;
            }
            let mut unit = <SiftColUnitC as FromZeros>::new_zeroed();
            let mut sel = <SiftColSelC as FromZeros>::new_zeroed();
            while col_scan_unit(so, snap, &mut unit, &mut sel, false, err)? {
                if sel.count > (*so).cap {
                    (*so).cap = sel.count.max((*so).cap * 2);
                    let bytes = (*so).cap as usize * size_of::<CItemPointerData>();
                    let mut np = ptr::null_mut();
                    if (*so).tids.is_null() {
                        check_status(palloc_try(bytes, &mut np, err))?;
                    } else {
                        check_status(repalloc_try(
                            ((*so).tids as *mut u8).cast(),
                            bytes,
                            &mut np,
                            err,
                        ))?;
                    }
                    (*so).tids = np as *mut CItemPointerData;
                }
                check_status(sift_rs_col_tids(&unit, &sel, (*so).tids, err))?;
                sel.count = col_tomb_keep(
                    so,
                    snap,
                    (*so).tids,
                    sel.count,
                    ptr::null(),
                    ptr::null_mut(),
                    err,
                )?;
                if sel.count == 0 {
                    continue;
                }
                check_status(tbm_add_tuples_try(
                    tbm.cast(),
                    (*so).tids,
                    sel.count as i32,
                    (*so).recheck,
                    err,
                ))?;
                ntids += sel.count as i64;
            }
            Ok(ntids)
        })();
        sift_r3_mcxt_switch(old);
        match body {
            Ok(v) => {
                if let Err(st) = col_scan_end_impl(so, true, err) {
                    return st;
                }
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_col_gettuple_inner(
    scan: *mut sift_abi::HostIndexScan,
    dir: c_int,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        let res = if (*so).ordered {
            ordered_next_impl(scan, so, dir, err)
        } else {
            col_unordered_next(scan, err)
        };
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_col_amrescan(
    scan: *mut sift_abi::HostIndexScan,
    keys: *const sift_abi::handles::ScanKeyData,
    _nkeys: c_int,
    _orderbys: *const sift_abi::handles::ScanKeyData,
    _norderbys: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        if let Err(st) = col_scan_end_impl(so, true, err) {
            return st;
        }
        amrescan_copy_keys(scan, keys.cast());
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_col_amendscan(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        if let Err(st) = ordered_end_impl(so, err) {
            return st;
        }
        let dirty = (*so).dirty_rows
            + if !(*so).src.is_null() {
                (*sift_col_counters((*so).src.cast())).dirty_rows as i64
            } else {
                0
            };
        fetch_end_pg(so);
        if !(*so).src.is_null() {
            crate::try_status!(sift_rs_col_close((*so).src.cast(), err));
        }
        amendscan_finish_pg_try(scan, so, dirty, err)
    }
}
pub unsafe fn sift_col_returns_str(
    desc: *const sift_abi::PgTupleDesc,
    a: c_int,
    nleaves: c_int,
    json: bool,
) -> bool {
    unsafe { returns_str_pg(desc.cast(), a, nleaves, json) }
}
pub unsafe fn sift_rs_col_ammarkpos(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        if !(*so).ordered {
            return invariant_fail_try(c"only ordered scan marks position".as_ptr(), err);
        }
        sift_col_ordered_mark(so);
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_col_amrestrpos(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let so = scan_opaque(scan);
        if !(*so).ordered {
            return invariant_fail_try(c"only ordered scan restores position".as_ptr(), err);
        }
        sift_col_ordered_restore(&*so);
        SiftStatus::Ok
    }
}
pub use crate::amscan::core::sift_rs_col_getbitmap_inner as sift_rs_col_amgetbitmap;
pub use crate::amscan::core::sift_rs_col_gettuple_inner as sift_rs_col_amgettuple;
