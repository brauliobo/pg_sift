use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{
    allocset_create, col_nwords, cseg_zone_try, ctest_make_try, sift_r3_mcxt_reset,
    sift_r3_mcxt_switch,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::SiftCZoneC;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::src_zone::SiftColPruneC;
use crate::scan::prune_point::{
    ScanPruneGroupTidsImplArgs, scan_prune_group_tids_impl, scan_prune_places_impl,
    scan_prune_point_impl, scan_prune_range_tids_impl, scan_prune_set_tids_impl, scan_window_empty,
};
use crate::scan::source::seg_test_impl;
use crate::scan::{
    COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_RANGE, COL_TEST_NOT_SET, COL_TEST_RANGE,
    COL_TEST_SET, ColCursorC, CsegPruneFullTryArgs, CsegPruneSetsTryArgs, PruneRangeC,
    SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS, SIFT_COLO_POINTS, SiftColZoneTestC, bit_set,
    bit_test, cseg_gorder_count_try, cseg_gorder_grouped_by, cseg_point_count, cseg_prune_full_try,
    cseg_prune_sets_try, cseg_set_kinds,
};
use crate::seg::SiftColSegmentC;
use crate::store_run::widescan::{sift_colw_is_wide_pred, sift_rs_colw_prune};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_host::SiftError;
use sift_pg_base::host_result;
const SIG_TEST_NVALS: c_int = 64;
struct RangeCols {
    first: Vec<usize>,
    l: Vec<i64>,
    h: Vec<i64>,
}
unsafe fn range_cols(
    ncols: usize,
    preds: *const SiftColPredC,
    npreds: usize,
    range: &[bool],
    lo: &[i64],
    hi: &[i64],
) -> RangeCols {
    let mut first = vec![0usize; npreds];
    let mut l = vec![0i64; npreds];
    let mut h = vec![0i64; npreds];
    let mut slot = vec![-1i32; ncols];
    for i in 0..npreds {
        if !range[i] {
            continue;
        }
        let col = unsafe { (*preds.add(i)).col } as usize;
        let s = if slot[col] >= 0 {
            slot[col] as usize
        } else {
            slot[col] = i as i32;
            i
        };
        first[i] = s;
        if s == i {
            l[s] = lo[i];
            h[s] = hi[i];
        } else {
            l[s] = l[s].max(lo[i]);
            h[s] = h[s].min(hi[i]);
        }
    }
    RangeCols { first, l, h }
}
unsafe fn range_hint(
    c: &ColCursorC,
    preds: *const SiftColPredC,
    npreds: usize,
    range: &[bool],
    lo: &[i64],
    hi: &[i64],
) -> Result<u32, SiftError> {
    unsafe {
        let ncols = (*(*(c.seg as *const SiftColSegmentC)).schema).ncols as usize;
        let rc = range_cols(ncols, preds, npreds, range, lo, hi);
        let mut best = u32::MAX;
        for (i, &is_range) in range.iter().enumerate().take(npreds) {
            if is_range && rc.first[i] == i {
                let mut cnt = u32::MAX;
                let col = (*preds.add(i)).col;
                sift_pg_base::host_result!(cseg_gorder_count_try(
                    c.seg, col, false, rc.l[i], rc.h[i], &mut cnt
                ))?;
                best = best.min(cnt);
            }
        }
        Ok(best)
    }
}
pub(crate) struct PruneGroupsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
    pub(crate) seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub(crate) c: &'a0 mut ColCursorC,
    pub(crate) preds: *const SiftColPredC,
    pub(crate) npreds: usize,
    pub(crate) lo: &'a1 [i64],
    pub(crate) hi: &'a2 [i64],
    pub(crate) range: &'a3 [bool],
    pub(crate) keep: *mut u64,
    pub(crate) gdone: &'a4 mut [bool],
}
unsafe fn prune_groups(
    PruneGroupsArgs {
        src,
        seg,
        c,
        preds,
        npreds,
        lo,
        hi,
        range,
        keep,
        gdone,
    }: PruneGroupsArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = (*(*(seg as *const SiftColSegmentC)).schema).ncols as usize;
        let rc = range_cols(ncols, preds, npreds, range, lo, hi);
        for i in 0..npreds {
            if !(range[i] && rc.first[i] == i) {
                continue;
            }
            let icol = (*preds.add(i)).col;
            for e in 0..npreds {
                if !range[e] || gdone[e] || lo[e] != hi[e] {
                    continue;
                }
                let ecol = (*preds.add(e)).col;
                if ecol == icol || !cseg_gorder_grouped_by(seg, icol, ecol) {
                    continue;
                }
                if scan_prune_group_tids_impl(ScanPruneGroupTidsImplArgs {
                    src,
                    c,
                    i: i as i32,
                    col: icol,
                    gcol: ecol,
                    group: lo[e],
                    lo: rc.l[i],
                    hi: rc.h[i],
                    keep,
                })? {
                    gdone[e] = true;
                    for (j, gd) in gdone.iter_mut().enumerate().take(npreds) {
                        if (*preds.add(j)).col == icol {
                            *gd = true;
                        }
                    }
                    break;
                }
            }
        }
        Ok(())
    }
}
unsafe fn make_test(
    src: *mut crate::abi::src::SiftColSourceC,
    def: *const SiftColDef,
    p: *const SiftColPredC,
    t: *mut SiftCTestC,
) -> Result<(), SiftError> {
    unsafe {
        (*(src as *mut SiftColSourceC)).cnt.tests_made += 1;
        host_result!(ctest_make_try(def, ptr::null_mut(), p, t))?;
    }
    Ok(())
}
unsafe fn num_test(
    src: *mut crate::abi::src::SiftColSourceC,
    def: *const SiftColDef,
    preds: *const SiftColPredC,
    i: usize,
    sig: bool,
    t: &mut SiftCTestC,
) -> Result<(), SiftError> {
    unsafe {
        let sp = src as *const SiftColSourceC;
        let (p, nsig) = (preds.add(i), (*sp).nsig as usize);
        if !sig || (*p).nvals < SIG_TEST_NVALS || i >= nsig {
            return make_test(src, def, p, t);
        }
        let (sigtest, sigcx) = ((*sp).sigtest, (*sp).sigcx);
        let mut slot = *sigtest.add(i);
        if slot.is_null() {
            let old = sift_r3_mcxt_switch(sigcx);
            let res = (|| -> Result<*mut SiftCTestC, SiftError> {
                let st_ptr =
                    pg_alloc(ptr::null_mut(), size_of::<SiftCTestC>(), 8, true)? as *mut SiftCTestC;
                make_test(src, def, p, st_ptr)?;
                Ok(st_ptr)
            })();
            sift_r3_mcxt_switch(old);
            slot = res?;
            *sigtest.add(i) = slot;
        }
        *t = *slot;
        Ok(())
    }
}
#[inline]
fn is_key_test(t: &SiftCTestC) -> bool {
    !t.chain
        && matches!(
            t.kind,
            COL_TEST_NONE
                | COL_TEST_NON_NULL
                | COL_TEST_RANGE
                | COL_TEST_NOT_RANGE
                | COL_TEST_SET
                | COL_TEST_NOT_SET
        )
}
unsafe fn prune_set_meets(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    preds: *const SiftColPredC,
    npreds: usize,
    keep: *mut u64,
    pr: &PruneRangeC,
    sig: bool,
) -> Result<(), SiftError> {
    unsafe {
        let cols = (*(*(seg as *const SiftColSegmentC)).schema).cols;
        for i in 0..npreds {
            if scan_window_empty(keep, pr) {
                break;
            }
            let pi = &*preds.add(i);
            let def = cols.add(pi.col as usize);
            if (*def).store != SIFT_COLS_INT || sift_colw_is_wide_pred(def, &*pi) {
                continue;
            }
            let mut t = SiftCTestC::default();
            num_test(src, def, preds, i, sig, &mut t)?;
            if t.kind != COL_TEST_SET || t.chain {
                continue;
            }
            let mut vals = core::slice::from_raw_parts(t.set, t.nset as usize).to_vec();
            for j in 0..npreds {
                if vals.is_empty() {
                    break;
                }
                if j == i {
                    continue;
                }
                let pj = &*preds.add(j);
                if pj.col != pi.col || sift_colw_is_wide_pred(def, &*pj) {
                    continue;
                }
                let mut u = SiftCTestC::default();
                num_test(src, def, preds, j, sig, &mut u)?;
                if !is_key_test(&u) {
                    continue;
                }
                vals.retain(|&v| crate::core::ctest::sift_ctest_key((&raw const u), v));
            }
            if vals.len() < t.nset as usize {
                t.kind = if vals.is_empty() {
                    COL_TEST_NONE
                } else {
                    COL_TEST_SET
                };
                t.set = vals.as_ptr();
                t.nset = vals.len() as u32;
                if !vals.is_empty() {
                    t.lo = vals[0];
                    t.hi = vals[vals.len() - 1];
                }
                t.fold_valid = false;
                sift_pg_base::guard::call_host(|__err| {
                    cseg_prune_full_try(
                        seg,
                        pi.col,
                        &t,
                        keep,
                        pr.ulo,
                        pr.uhi,
                        CsegPruneFullTryArgs::new(pr.setcut, true, __err),
                    )
                })?;
            }
        }
        Ok(())
    }
}
unsafe fn prune_preds(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    preds: *const SiftColPredC,
    npreds: usize,
    keep: *mut u64,
    pr: &PruneRangeC,
    sig: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut lo = vec![0i64; npreds.max(1)];
        let mut hi = vec![0i64; npreds.max(1)];
        let mut range = vec![false; npreds.max(1)];
        let mut late = vec![false; npreds.max(1)];
        let mut gdone = vec![false; npreds.max(1)];
        let mut set_ptrs = vec![ptr::null::<i64>(); npreds.max(1)];
        let mut nset = vec![0u32; npreds.max(1)];
        let (cols, flags) = (
            (*(*(seg as *const SiftColSegmentC)).schema).cols,
            (*(src as *const SiftColSourceC)).flags,
        );
        if !pr.top.is_null() {
            (*pr.top).others = npreds > 1;
            (*pr.top).rhint = u32::MAX;
        }
        for pass in 0..2 {
            if pass == 1
                && npreds > 1
                && !pr.top.is_null()
                && (flags & SIFT_COLO_POINT_TIDS) != 0
                && (flags & SIFT_COLO_POINT_ROWS) == 0
            {
                let mut first: c_int = -1;
                let mut keys = false;
                for i in 0..npreds {
                    let pi = &*preds.add(i);
                    let def = cols.add(pi.col as usize);
                    if range[i]
                        || sift_colw_is_wide_pred(def, &*pi)
                        || cseg_point_count(seg, pi.col) == 0
                    {
                        continue;
                    }
                    if first < 0 {
                        first = pi.col;
                    }
                    keys |= pi.col != first;
                    if (*def).store == SIFT_COLS_STR {
                        continue;
                    }
                    let mut t = SiftCTestC::default();
                    num_test(src, def, preds, i, sig, &mut t)?;
                    range[i] = t.kind == COL_TEST_RANGE;
                    lo[i] = t.lo;
                    hi[i] = t.hi;
                }
                if keys {
                    let rh = range_hint(&*pr.top, preds, npreds, &range, &lo, &hi)?;
                    (*pr.top).rhint = rh;
                }
            }
            for i in 0..npreds {
                let pi = &*preds.add(i);
                let def = cols.add(pi.col as usize);
                let has_pt = !pr.top.is_null() && cseg_point_count(seg, pi.col) > 0;
                if has_pt != (pass == 1) {
                    continue;
                }
                if scan_window_empty(keep, pr) {
                    break;
                }
                if sift_colw_is_wide_pred(def, &*pi) {
                    sift_rs_colw_prune(seg, &*pi, keep)?;
                    continue;
                }
                if pass == 1
                    && (*def).store == SIFT_COLS_STR
                    && !pr.top.is_null()
                    && scan_prune_places_impl(src, &mut *pr.top, i as i32, pi.col, pi, keep)?
                {
                    continue;
                }
                let mut t = SiftCTestC::default();
                if (*def).store == SIFT_COLS_STR {
                    seg_test_impl(src, seg, def, pi, &mut t)?;
                } else {
                    num_test(src, def, preds, i, sig, &mut t)?;
                }
                let pt_done = pass == 1
                    && !pr.top.is_null()
                    && scan_prune_point_impl(src, seg, &mut *pr.top, i as i32, pi.col, &t, keep)?;
                if !pt_done {
                    late[i] = npreds > 1 && cseg_set_kinds(seg, pi.col) != 0;
                    sift_pg_base::guard::call_host(|__err| {
                        cseg_prune_full_try(
                            seg,
                            pi.col,
                            &t,
                            keep,
                            pr.ulo,
                            pr.uhi,
                            CsegPruneFullTryArgs::new(pr.setcut, !late[i], __err),
                        )
                    })?;
                }
                range[i] = t.kind == COL_TEST_RANGE;
                lo[i] = t.lo;
                hi[i] = t.hi;
                if t.kind == COL_TEST_SET && pass == 0 {
                    set_ptrs[i] = t.set;
                    nset[i] = t.nset;
                }
            }
        }
        for (i, &is_late) in late.iter().enumerate().take(npreds) {
            if !is_late {
                continue;
            }
            if scan_window_empty(keep, pr) {
                break;
            }
            let pi = &*preds.add(i);
            let def = cols.add(pi.col as usize);
            let mut t = SiftCTestC::default();
            if (*def).store == SIFT_COLS_STR {
                seg_test_impl(src, seg, def, pi, &mut t)?;
            } else {
                num_test(src, def, preds, i, sig, &mut t)?;
            }
            sift_pg_base::guard::call_host(|__err| {
                cseg_prune_full_try(
                    seg,
                    pi.col,
                    &t,
                    keep,
                    pr.ulo,
                    pr.uhi,
                    CsegPruneFullTryArgs::new(pr.setcut, true, __err),
                )
            })?;
        }
        if !pr.top.is_null() {
            prune_groups(PruneGroupsArgs {
                src,
                seg,
                c: &mut *pr.top,
                preds,
                npreds,
                lo: &lo,
                hi: &hi,
                range: &range,
                keep,
                gdone: &mut gdone,
            })?;
        }
        for i in 0..npreds {
            if !range[i] {
                continue;
            }
            if scan_window_empty(keep, pr) {
                break;
            }
            let icol = (*preds.add(i)).col;
            let mut t = SiftCTestC::default();
            t.kind = COL_TEST_RANGE;
            t.lo = lo[i];
            t.hi = hi[i];
            let mut n = 1;
            for j in (i + 1)..npreds {
                if range[j] && (*preds.add(j)).col == icol {
                    t.lo = t.lo.max(lo[j]);
                    t.hi = t.hi.min(hi[j]);
                    range[j] = false;
                    n += 1;
                }
            }
            if n > 1 && t.lo <= t.hi {
                sift_pg_base::guard::call_host(|__err| {
                    cseg_prune_sets_try(CsegPruneSetsTryArgs {
                        seg,
                        col: icol,
                        t: &t,
                        keep,
                        ulo: pr.ulo,
                        uhi: pr.uhi,
                        setcut: pr.setcut,
                        err: __err,
                    })
                })?;
            }
            if !pr.top.is_null() && !gdone[i] {
                let _ = scan_prune_range_tids_impl(
                    src,
                    &mut *pr.top,
                    i as i32,
                    icol,
                    t.lo,
                    t.hi,
                    keep,
                )?;
            }
        }
        prune_set_meets(src, seg, preds, npreds, keep, pr, sig)?;
        if !pr.top.is_null() {
            for i in 0..npreds {
                if set_ptrs[i].is_null() {
                    continue;
                }
                if scan_window_empty(keep, pr) {
                    break;
                }
                let icol = (*preds.add(i)).col;
                let _ = scan_prune_set_tids_impl(
                    src,
                    &mut *pr.top,
                    i as i32,
                    icol,
                    set_ptrs[i],
                    nset[i],
                    keep,
                )?;
            }
        }
        Ok(())
    }
}
unsafe fn prune_zone(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    z: &SiftColPruneC,
    keep: *mut u64,
    pr: &PruneRangeC,
) -> Result<(), SiftError> {
    unsafe {
        let nsb = (*(seg as *const SiftColSegmentC)).nsb;
        let nw = col_nwords(nsb as usize);
        prune_preds(src, seg, z.preds, z.npreds.max(0) as usize, keep, pr, false)?;
        if z.any {
            let mut any = vec![0u64; nw];
            let mut kid = vec![0u64; nw];
            for i in 0..(z.nkids.max(0) as usize) {
                ptr::copy_nonoverlapping(keep, kid.as_mut_ptr(), nw);
                prune_zone(src, seg, &*z.kids.add(i), kid.as_mut_ptr(), pr)?;
                for w in 0..nw {
                    any[w] |= kid[w];
                }
            }
            ptr::copy_nonoverlapping(any.as_ptr(), keep, nw);
        } else {
            for i in 0..(z.nkids.max(0) as usize) {
                prune_zone(src, seg, &*z.kids.add(i), keep, pr)?;
            }
        }
        Ok(())
    }
}
#[inline]
unsafe fn pred_bytes(src: *const crate::abi::src::SiftColSourceC, col: c_int) -> bool {
    let store = unsafe {
        let sc = (*(src as *const SiftColSourceC)).schema;
        (*(*sc).cols.add(col as usize)).store
    };
    store != SIFT_COLS_INT && store != SIFT_COLS_F4 && store != SIFT_COLS_F8
}
unsafe fn sig_same(
    src: *const crate::abi::src::SiftColSourceC,
    p: *const SiftColPredC,
    n: c_int,
) -> bool {
    unsafe {
        let (nsig, sig, sigsrc) = {
            let sp = &*(src as *const SiftColSourceC);
            (
                sp.nsig,
                sp.sig as *const SiftColPredC,
                sp.sigsrc as *const *const SiftColValueC,
            )
        };
        if nsig != n {
            return false;
        }
        for i in 0..(n as usize) {
            let (a, b) = (&*sig.add(i), &*p.add(i));
            if a.col != b.col || a.op != b.op || a.nvals != b.nvals {
                return false;
            }
            if b.nvals >= SIG_TEST_NVALS && b.vals == *sigsrc.add(i) {
                continue;
            }
            let is_str = pred_bytes(src, b.col);
            let nv = b.nvals.max(0) as usize;
            if !is_str && nv > 0 {
                let ab = core::slice::from_raw_parts(
                    a.vals as *const u8,
                    nv * size_of::<SiftColValueC>(),
                );
                let bb = core::slice::from_raw_parts(
                    b.vals as *const u8,
                    nv * size_of::<SiftColValueC>(),
                );
                if ab == bb {
                    continue;
                }
            }
            for j in 0..nv {
                let (x, y) = (&*a.vals.add(j), &*b.vals.add(j));
                if x.len != y.len
                    || x.lo != y.lo
                    || x.isnull != y.isnull
                    || x.overflow != y.overflow
                    || x.tag != y.tag
                {
                    return false;
                }
                if is_str && y.len > 0 {
                    let (xs, ys) = (
                        core::slice::from_raw_parts(x.v as *const u8, y.len as usize),
                        core::slice::from_raw_parts(y.v as *const u8, y.len as usize),
                    );
                    if xs != ys {
                        return false;
                    }
                } else if x.v != y.v {
                    return false;
                }
            }
        }
        true
    }
}
mod seg;
pub use seg::*;
